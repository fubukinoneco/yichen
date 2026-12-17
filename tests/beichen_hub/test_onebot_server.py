from __future__ import annotations

import asyncio
import base64
import json
import socket
import threading
from dataclasses import replace
from datetime import timedelta
from hashlib import sha256
from pathlib import Path
from types import SimpleNamespace

import pytest
import websockets

from core.beichen_hub.contracts import (
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    EventType,
    HubResponse,
    HubResponseKind,
    HubRunStatus,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    OutboundIntentStatus,
    OutputDeliveryModality,
    OutboundSegmentStatus,
    ReplyTarget,
    ResponseAttachmentItem,
    ResponseConfirmationRequestItem,
    ResponseInputRequestItem,
    ResponseDelivery,
    ResponseDeliveryStatus,
    ResponseTextItem,
    RunDirective,
    RunDirectiveKind,
    PendingInteraction,
    SubmissionResult,
    new_attachment_id,
    new_event_id,
    new_response_id,
    new_run_id,
    new_wait_id,
    new_invocation_id,
    utc_now,
)
from core.beichen_hub.connectors import (
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatReplyConfig,
    NapCatSettingsStore,
    OneBotReverseWebSocketServer,
)
from core.beichen_hub.connectors.interaction_text import interaction_code
from core.beichen_hub.connectors.napcat import NapCatSegmentationConfig
from core.beichen_hub.connectors.napcat_reply import ReplyReader, private_reply_body_digest
from core.beichen_hub.runtime import BeichenHubRuntime
from core.beichen_hub.run_repository import RunRecord
from core.beichen_hub.runtime_config import HubRuntimeConfig
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import (
    InMemoryResponseOutboxRepository,
    ResponseDeliveryService,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.interaction_answers import parse_confirmation_reply
from core.beichen_hub.public_media import PUBLIC_MEDIA_ATTACHMENT
from core.beichen_hub.state_store import (
    ConnectorIngressStatus,
    RuntimeStateConfig,
    RuntimeStateService,
)


def _image_connector() -> NapCatQQConnector:
    return NapCatQQConnector(
        settings=NapCatQQSettings(
            channel_id="test-channel",
            model_id="test-model",
        )
    )


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _verified_interaction_context():
    async def verify_account():
        return None

    return SimpleNamespace(verify_account=verify_account, still_current=lambda: True)


def _settings_store(tmp_path, *, port: int) -> NapCatSettingsStore:
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_settings.json",
        route_provider=lambda: [],
    )
    store.update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": port,
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            }
        }
    )
    return store


def _speech_settings_store(
    tmp_path,
    *,
    port: int,
    tts_dual_output: bool = True,
) -> NapCatSettingsStore:
    routes = [
        {
            "provider_id": "local",
            "channel_id": "local_placeholder",
            "model_id": "local_all",
            "enabled": True,
            "operations": ["chat"],
        },
        {
            "provider_id": "local",
            "channel_id": "local_stt",
            "model_id": "sensevoice_zh_int8",
            "enabled": True,
            "operations": ["speech_to_text"],
        },
        {
            "provider_id": "local",
            "channel_id": "local_tts",
            "model_id": "vits_aishell3_zh_int8",
            "enabled": True,
            "operations": ["text_to_speech"],
        },
    ]
    store = NapCatSettingsStore(
        tmp_path / "napcat_qq_speech_settings.json",
        route_provider=lambda: routes,
    )
    store.update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": port,
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            },
            "channel_id": "local_placeholder",
            "model_id": "local_all",
            "speech": {
                "stt_enabled": True,
                "stt_channel_id": "local_stt",
                "stt_model_id": "sensevoice_zh_int8",
                "record_allowed_roots": [str(tmp_path)],
                "tts_enabled": True,
                "tts_channel_id": "local_tts",
                "tts_model_id": "vits_aishell3_zh_int8",
                "tts_dual_output": tts_dual_output,
            },
        }
    )
    return store


def _image_settings_store(
    tmp_path,
    *,
    port: int,
    allowed_root=None,
    max_inline_bytes: int = 5 * 1024 * 1024,
) -> NapCatSettingsStore:
    store = NapCatSettingsStore(
        tmp_path / f"napcat_qq_image_settings_{port}.json",
        route_provider=lambda: [
            {
                "provider_id": "test",
                "channel_id": "test-channel",
                "model_id": "test-model",
                "enabled": True,
                "operations": ["chat"],
            }
        ],
    )
    payload = {
        "reverse_websocket": {
            "host": "127.0.0.1",
            "port": port,
            "path": "/ws",
            "token": None,
            "heartbeat_interval_ms": 1000,
            "reconnect_interval_ms": 1000,
        },
        "channel_id": "test-channel",
        "model_id": "test-model",
    }
    if allowed_root is not None or max_inline_bytes != 5 * 1024 * 1024:
        payload["media"] = {
            "image_allowed_roots": (
                [str(allowed_root)] if allowed_root is not None else []
            ),
            "max_inline_bytes": max_inline_bytes,
        }
    store.update(payload)
    return store


def test_listener_restart_clears_stale_bind_fallback_health(tmp_path) -> None:
    first_port = _free_port()
    store = _settings_store(tmp_path, port=first_port)
    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(),
        settings_store=store,
        claim_responses=lambda **kwargs: (),
        ack_response=lambda response_id, **kwargs: None,
        nack_response=lambda response_id, **kwargs: None,
    )
    server._bind_fallback_error = "OSError: stale bind failure; fallback to 127.0.0.1"
    server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
    try:
        first_health = server.health()
        assert first_health["status"] == "healthy"
        assert first_health["bind_fallback_error"] is None
        assert first_health["bound_port"] == first_port
    finally:
        server.stop()

    second_port = _free_port()
    store.update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": second_port,
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            }
        }
    )
    server._bind_fallback_error = "OSError: stale error from the previous generation"
    server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
    try:
        restarted_health = server.health()
        assert restarted_health["status"] == "healthy"
        assert restarted_health["bind_fallback_error"] is None
        assert restarted_health["bound_port"] == second_port
        assert restarted_health["bound_host"] == "127.0.0.1"
    finally:
        server.stop()


def test_onebot_login_identity_refresh_reads_live_account_and_clears_on_disconnect(
    tmp_path,
) -> None:
    async def run_case() -> None:
        store = _settings_store(tmp_path, port=_free_port())
        store.update({"bot_qq": "11111"})
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=store,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as websocket:
                deadline = asyncio.get_running_loop().time() + 2
                while (
                    server.health()["connected_clients"] != 1
                    and asyncio.get_running_loop().time() < deadline
                ):
                    await asyncio.sleep(0.02)
                assert server.health()["connected_clients"] == 1

                # Health only exposes the cache; it must not issue OneBot actions.
                assert server.health()["login_identity"]["status"] == "unavailable"
                with pytest.raises(asyncio.TimeoutError):
                    await asyncio.wait_for(websocket.recv(), timeout=0.05)

                refresh = asyncio.create_task(
                    asyncio.to_thread(server.refresh_login_identity)
                )
                action = json.loads(await asyncio.wait_for(websocket.recv(), timeout=2))
                assert action["action"] == "get_login_info"
                assert action["params"] == {}
                assert action["echo"].startswith("beichen:login-info:")
                await websocket.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"user_id": 22222, "nickname": "Live QQ"},
                            "echo": action["echo"],
                        }
                    )
                )
                identity = await asyncio.wait_for(refresh, timeout=2)
                assert identity["status"] == "available"
                assert identity["user_id"] == "22222"
                assert identity["nickname"] == "Live QQ"
                assert identity["error_code"] is None
                assert server.health()["login_identity"] == identity

            deadline = asyncio.get_running_loop().time() + 2
            while (
                server.health()["connected_clients"] != 0
                and asyncio.get_running_loop().time() < deadline
            ):
                await asyncio.sleep(0.02)
            assert server.health()["connected_clients"] == 0
            assert server.health()["login_identity"] == {
                "status": "unavailable",
                "user_id": None,
                "nickname": None,
                "observed_at": None,
                "connection_generation": None,
                "error_code": None,
            }
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_login_identity_refresh_never_uses_configured_bot_number(tmp_path) -> None:
    store = _settings_store(tmp_path, port=_free_port())
    store.update({"bot_qq": "11111"})
    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(),
        settings_store=store,
        claim_responses=lambda **kwargs: (),
        ack_response=lambda response_id, **kwargs: None,
        nack_response=lambda response_id, **kwargs: None,
    )

    identity = server.refresh_login_identity()

    assert identity == {
        "status": "unavailable",
        "user_id": None,
        "nickname": None,
        "observed_at": None,
        "connection_generation": None,
        "error_code": "onebot.login_identity_connection_unavailable",
    }
    assert server.health()["login_identity"] == {
        "status": "unavailable",
        "user_id": None,
        "nickname": None,
        "observed_at": None,
        "connection_generation": None,
        "error_code": None,
    }


def test_onebot_login_identity_old_connection_result_cannot_replace_new_generation(
    tmp_path,
) -> None:
    async def run_case() -> None:
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        replacement = object()

        class OldConnection:
            async def send(self, serialized: str) -> None:
                action = json.loads(serialized)
                with server._lock:
                    server._active_ingress_websocket = replacement
                    server._advance_connection_generation_locked()
                server._pending_echo[action["echo"]].set_result(
                    {
                        "status": "ok",
                        "retcode": 0,
                        "data": {"user_id": 22222, "nickname": "Old QQ"},
                        "echo": action["echo"],
                    }
                )

        old_connection = OldConnection()
        server._loop = asyncio.get_running_loop()
        with server._lock:
            server._active_ingress_websocket = old_connection
            server._connection_generation = 7

        try:
            identity = await server._refresh_login_identity_on_loop()
            assert identity == {
                "status": "unavailable",
                "user_id": None,
                "nickname": None,
                "observed_at": None,
                "connection_generation": 8,
                "error_code": "onebot.login_identity_connection_changed",
            }
            assert server.health()["login_identity"]["status"] == "unavailable"
            assert server.health()["login_identity"]["user_id"] is None
        finally:
            server._loop = None

    asyncio.run(run_case())


def test_partial_quote_is_not_a_transport_error() -> None:
    from unittest.mock import Mock
    from core.beichen_hub.system_event_vocabulary import PUBLIC_EVENT_NAMES

    server = Mock(spec=OneBotReverseWebSocketServer)
    for kind in ("forward", "reply"):
        name = f"onebot.{kind}.preprocess_incomplete"
        assert name in PUBLIC_EVENT_NAMES
        OneBotReverseWebSocketServer._record_quote_outcome(server, name, {"reasons": ["some_content_unavailable"]})
        server._record_event.assert_called_once()
        server._record_error.assert_not_called()
        server.reset_mock()
        OneBotReverseWebSocketServer._record_quote_outcome(server, name, {"reasons": ["connection_changed", "some_content_unavailable"]})
        server._record_error.assert_called_once()
        server.reset_mock()


def test_onebot_reverse_websocket_accepts_group_memory_event(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        {
                            "post_type": "message",
                            "message_type": "group",
                            "message_id": 501,
                            "group_id": 10001,
                            "user_id": 20002,
                            "self_id": 30003,
                            "sender": {"user_id": 20002, "card": "Tester"},
                            "message": [
                                {"type": "text", "data": {"text": "memory only"}}
                            ],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert accepted
            event = accepted[0]
            assert event.source.adapter == "napcat.qq.main"
            assert event.reply_target is None
            assert event.payload.kind == "message"
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_image_with_http_url_does_not_request_local_export(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []
        artifact_dir = tmp_path / "artifacts"
        artifact_dir.mkdir()

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=_image_settings_store(
                tmp_path,
                port=_free_port(),
                allowed_root=tmp_path,
            ),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        _private_image_event(
                            510,
                            {"file": "remote-1", "url": "https://example.test/a.png"},
                        )
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
                with pytest.raises(asyncio.TimeoutError):
                    await asyncio.wait_for(ws.recv(), timeout=0.1)
            locator = accepted[0].payload.content[1].attachment.locators[0]
            assert locator.kind.value == "url"
            assert locator.value == "https://example.test/a.png"
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_image_without_url_is_copied_to_controlled_artifacts(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []
        cache_root = tmp_path / "napcat-cache"
        artifact_dir = tmp_path / "artifacts"
        cache_root.mkdir()
        artifact_dir.mkdir()
        exported = cache_root / "napcat-export.bin"
        exported.write_bytes(b"\x89PNG\r\n\x1a\n" + b"real-image")

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        store = _image_settings_store(
            tmp_path,
            port=_free_port(),
            allowed_root=cache_root,
        )
        assert store.load().media.image_allowed_roots == [str(cache_root)]
        server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=store,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(_private_image_event(511, {
                        "file": "cache-key-1", "file_size": exported.stat().st_size,
                    }))
                )
                action = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert action["action"] == "get_image"
                assert action["params"] == {"file": "cache-key-1"}
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"file": str(exported)},
                            "echo": action["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            content = accepted[0].payload.content
            assert [part.text if hasattr(part, "text") else None for part in content] == [
                "before",
                None,
                "after",
            ]
            attachment = content[1].attachment
            locator = attachment.locators[0]
            copied = artifact_dir / Path(locator.value).name
            assert locator.kind.value == "local_path"
            assert copied.resolve() == Path(locator.value)
            assert copied.read_bytes() == exported.read_bytes()
            assert copied.suffix == ".png"
            assert attachment.mime_type == "image/png"
            assert attachment.size_bytes == len(exported.read_bytes())
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_default_media_config_uses_get_file_base64_fallback(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []
        artifact_dir = tmp_path / "artifacts"
        artifact_dir.mkdir()
        content = b"\x89PNG\r\n\x1a\n" + b"default-base64-image"
        store = _image_settings_store(tmp_path, port=_free_port())
        assert store.load().media.image_allowed_roots == []

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=store,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        _private_image_event(
                            513,
                            {"file": "cache-key-default", "file_size": len(content)},
                        )
                    )
                )
                get_image = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert get_image["action"] == "get_image"
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"file": "C:/NapCat/private/cache-image.png"},
                            "echo": get_image["echo"],
                        }
                    )
                )
                get_file = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert get_file == {
                    "action": "get_file",
                    "params": {"file_id": "cache-key-default"},
                    "echo": get_file["echo"],
                }
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {
                                "base64": base64.b64encode(content).decode("ascii"),
                                "file_name": "received.png",
                            },
                            "echo": get_file["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            attachment = accepted[0].payload.content[1].attachment
            locator = attachment.locators[0]
            assert locator.kind.value == "local_path"
            assert Path(locator.value).read_bytes() == content
            assert attachment.mime_type == "image/png"
        finally:
            server.stop()

    asyncio.run(run_case())


@pytest.mark.parametrize(
    "invalid_kind",
    ["outside", "forged", "action_failed"],
)
def test_onebot_invalid_local_image_degrades_to_an_unavailable_attachment(
    tmp_path,
    invalid_kind: str,
) -> None:
    async def run_case() -> None:
        accepted = []
        errors = []
        cache_root = tmp_path / "napcat-cache"
        outside_root = tmp_path / "outside"
        artifact_dir = tmp_path / "artifacts"
        cache_root.mkdir()
        outside_root.mkdir()
        artifact_dir.mkdir()
        exported = (
            outside_root / "outside.png"
            if invalid_kind == "outside"
            else cache_root / f"{invalid_kind}.png"
        )
        if invalid_kind == "forged":
            exported.write_bytes(b"not-a-real-image")
        else:
            exported.write_bytes(b"\x89PNG\r\n\x1a\n" + b"outside")

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=_image_settings_store(
                tmp_path,
                port=_free_port(),
                allowed_root=cache_root,
                max_inline_bytes=16,
            ),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            recorder=SimpleNamespace(
                record_error=lambda **kwargs: errors.append(kwargs),
                record_process_event=lambda payload: None,
            ),
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(_private_image_event(512, {
                        "file": "cache-key-2", "file_size": exported.stat().st_size,
                    }))
                )
                action = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                response = {
                    "status": "ok",
                    "retcode": 0,
                    "data": {"file": str(exported)},
                    "echo": action["echo"],
                }
                if invalid_kind == "action_failed":
                    response.update(
                        {
                            "status": "failed",
                            "retcode": 100,
                            "data": None,
                        }
                    )
                await ws.send(json.dumps(response))
                fallback = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert fallback["action"] == "get_file"
                assert fallback["params"] == {"file_id": "cache-key-2"}
                await ws.send(
                    json.dumps(
                        {
                            "status": "failed",
                            "retcode": 100,
                            "data": None,
                            "echo": fallback["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            content = accepted[0].payload.content
            attachment = content[1].attachment
            assert attachment.locators[0].kind.value == "provider"
            assert attachment.locators[0].value == "cache-key-2"
            assert attachment.metadata["beichen_qq_attachment_reference_only"] is True
            assert [part.text for part in content if part.kind == "text"] == [
                "before",
                "after",
            ]
            hints = [part for part in content if part.kind == "structured"]
            assert len(hints) == 1
            assert hints[0].content_type == "system_hint"
            assert hints[0].data["content"] == (
                "内部信息：已收到 QQ 图片，但无法安全读取该图片内容。"
            )
            assert hints[0].data["metadata"] == {
                "source": "onebot_media_preprocessing",
                "code": "image_materialization_failed",
            }
            standard = accepted[0].metadata["standard_information"]
            assert standard["metadata"]["media_preprocessing"] == [
                {
                    "source": "onebot_media_preprocessing",
                    "code": "image_materialization_failed",
                }
            ]
            assert not any(artifact_dir.iterdir())
            assert any(
                error["name"] == "onebot.image.materialization_failed"
                for error in errors
            )
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_reverse_websocket_sends_and_acks_response(tmp_path) -> None:
    async def run_case() -> None:
        acked = []
        nacked = []
        publication_started = []
        publication_uncertain = []
        delivery = _delivery()
        pending = [delivery]

        def claim_responses(**kwargs):
            if pending:
                return (pending.pop(0),)
            return ()

        def ack_response(response_id, **kwargs):
            acked.append((response_id, kwargs))

        def nack_response(response_id, **kwargs):
            nacked.append((response_id, kwargs))

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=claim_responses,
            ack_response=ack_response,
            nack_response=nack_response,
            mark_response_publication_started=lambda response_id, **kwargs: (
                publication_started.append((response_id, kwargs))
            ),
            mark_response_publication_uncertain=lambda response_id, **kwargs: (
                publication_uncertain.append((response_id, kwargs))
            ),
            poll_interval_seconds=0.02,
            action_timeout_seconds=2,
        )
        server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                raw = await asyncio.wait_for(ws.recv(), timeout=2)
                payload = json.loads(raw)
                assert payload["action"] == "send_private_msg"
                assert payload["params"]["user_id"] == 20002
                assert payload["params"]["message"] == [
                    {"type": "text", "data": {"text": "hello qq"}}
                ]
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9001},
                            "echo": payload["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not acked and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert acked == [
                (
                    delivery.response.response_id,
                    {
                        "consumer_id": "napcat.qq.main.onebot",
                        "lease_id": delivery.lease_id,
                    },
                )
            ]
            assert nacked == []
            assert publication_started == [
                (
                    delivery.response.response_id,
                    {
                        "consumer_id": "napcat.qq.main.onebot",
                        "lease_id": delivery.lease_id,
                    },
                )
            ]
            assert publication_uncertain == []
        finally:
            server.stop()

    asyncio.run(run_case())


@pytest.mark.parametrize("action", ["send_private_msg", "send_group_msg"])
def test_onebot_send_action_requires_complete_success_receipt(action: str) -> None:
    result = {
        "status": "ok",
        "retcode": 0,
        "data": {"message_id": 9001},
    }

    assert OneBotReverseWebSocketServer._onebot_action_succeeded(
        result,
        action=action,
    )


@pytest.mark.parametrize(
    "result",
    [
        {"status": "ok", "retcode": 100, "data": {"message_id": 9001}},
        {"status": "failed", "retcode": 0, "data": {"message_id": 9001}},
    ],
)
def test_onebot_send_action_rejects_status_retcode_contradiction(result) -> None:
    assert not OneBotReverseWebSocketServer._onebot_action_succeeded(
        result,
        action="send_private_msg",
    )


def test_onebot_send_action_rejects_missing_message_id() -> None:
    result = {"status": "ok", "retcode": 0, "data": {}}

    assert not OneBotReverseWebSocketServer._onebot_action_succeeded(
        result,
        action="send_group_msg",
    )
    assert (
        OneBotReverseWebSocketServer._onebot_error_code(
            result,
            action="send_group_msg",
        )
        == "onebot_message_id_missing"
    )


def test_onebot_action_rejects_explicit_failure_but_keeps_non_send_contract() -> None:
    explicit_failure = {"status": "failed", "retcode": 1404}

    assert not OneBotReverseWebSocketServer._onebot_action_succeeded(
        explicit_failure,
        action="get_record",
    )
    assert (
        OneBotReverseWebSocketServer._onebot_error_code(
            explicit_failure,
            action="get_record",
        )
        == "onebot_retcode_1404"
    )
    assert OneBotReverseWebSocketServer._onebot_action_succeeded(
        {"status": "ok", "data": {"file": "voice.wav"}},
        action="get_record",
    )


def test_delivered_qq_input_request_converts_next_same_actor_message(tmp_path) -> None:
    async def run_case() -> None:
        connector = NapCatQQConnector(
            settings=NapCatQQSettings(
                channel_id="test-channel",
                model_id="test-model",
            )
        )
        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        run_id = new_run_id()
        interaction_id = new_wait_id()
        response = HubResponse(
            run_id=run_id,
            inbound_event_id=new_event_id(),
            sequence=1,
            kind=HubResponseKind.INTERACTION,
            reply_target=ReplyTarget(
                adapter="napcat.qq.main",
                instance_id="napcat-main",
                address={
                    "scope": "direct",
                    "user_id": "20002",
                    "actor_id": "20002",
                },
                metadata={"onebot_account_id": "10001"},
            ),
            items=[
                ResponseInputRequestItem(
                    interaction_id=interaction_id,
                    prompt="请提供文件名",
                )
            ],
        )
        delivery = ResponseDelivery(
            response=response,
            emission_key="interaction:test",
            status=ResponseDeliveryStatus.LEASED,
            attempt_count=1,
            consumer_id="napcat.qq.main.onebot",
            lease_id="lease-interaction",
            lease_expires_at=utc_now() + timedelta(seconds=30),
        )
        pending = SimpleNamespace(
            interaction_id=interaction_id,
            expires_at=None,
        )
        server._get_run = lambda actual_run_id: SimpleNamespace(
            status=HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=pending,
        )
        server._remember_delivered_interaction(delivery)
        information = connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "private",
                "message_id": 44,
                "user_id": 20002,
                "self_id": 10001,
                "sender": {"nickname": "tester"},
                "message": [{"type": "text", "data": {"text": "报告.txt"}}],
            }
        )
        inbound = connector.bridge.to_inbound_event(information)

        typed = await server._interaction_response_event(object(), inbound, read_context=_verified_interaction_context())

        assert typed is not None
        assert isinstance(typed.payload, InteractionResponsePayload)
        assert typed.payload.run_id == run_id
        assert typed.payload.interaction_kind == InteractionKind.INPUT
        assert typed.payload.content[0].text == "报告.txt"
        assert typed.payload.reply_text == "报告.txt"
        assert typed.execution is None
        server._forget_submitted_interaction(typed)
        assert server._pending_interactions == {}

    asyncio.run(run_case())


def test_pending_group_interaction_response_is_direct_without_a_new_trigger(
    tmp_path,
) -> None:
    async def run_case() -> None:
        connector = NapCatQQConnector(
            settings=NapCatQQSettings(
                bot_qq="30003",
                reply=NapCatReplyConfig(
                    group_random_reply_rate=0,
                    group_regex_triggers=[],
                    wake_words=[],
                ),
            )
        )
        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        run_id = new_run_id()
        interaction_id = new_wait_id()
        server._pending_interactions["qq:group:10001"] = [
            {
                "run_id": run_id,
                "interaction_id": interaction_id,
                "kind": "input",
                "actor_id": "20002",
                "account_id": "30003",
            }
        ]
        server._get_run = lambda actual_run_id: SimpleNamespace(
            status=HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=SimpleNamespace(
                interaction_id=interaction_id,
                expires_at=None,
                options=["更新文档", "只报告"],
            ),
        )
        information = connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "group",
                "message_id": 45,
                "group_id": 10001,
                "user_id": 20002,
                "self_id": 30003,
                "sender": {"nickname": "tester"},
                "message": [{"type": "text", "data": {"text": f"#{interaction_code(interaction_id)} B"}}],
            }
        )
        inbound = connector.bridge.to_inbound_event(information)
        assert inbound.direct_user_interaction is False

        typed = await server._interaction_response_event(object(), inbound, read_context=_verified_interaction_context())

        assert typed is not None
        assert isinstance(typed.payload, InteractionResponsePayload)
        assert typed.payload.content[0].text == "只报告"
        assert typed.payload.reply_text == f"#{interaction_code(interaction_id)} B"
        assert typed.direct_user_interaction is True
        assert typed.execution is None

    asyncio.run(run_case())


def test_unclear_pending_group_confirmation_remains_direct_record_only(
    tmp_path,
) -> None:
    async def run_case() -> None:
        connector = NapCatQQConnector(
            settings=NapCatQQSettings(
                bot_qq="30003",
                reply=NapCatReplyConfig(
                    group_random_reply_rate=0,
                    group_regex_triggers=[],
                    wake_words=[],
                ),
            )
        )
        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        run_id = new_run_id()
        interaction_id = new_wait_id()
        server._pending_interactions["qq:group:10001"] = [
            {
                "run_id": run_id,
                "interaction_id": interaction_id,
                "kind": "confirmation",
                "actor_id": "20002",
                "account_id": "30003",
            }
        ]
        server._get_run = lambda actual_run_id: SimpleNamespace(
            status=HubRunStatus.WAITING_FOR_CONFIRMATION,
            pending_interaction=SimpleNamespace(
                interaction_id=interaction_id,
                expires_at=None,
            ),
        )
        information = connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "group",
                "message_id": 46,
                "group_id": 10001,
                "user_id": 20002,
                "self_id": 30003,
                "sender": {"nickname": "tester"},
                "message": [{"type": "text", "data": {"text": f"#{interaction_code(interaction_id)} 我再想想"}}],
            }
        )
        inbound = connector.bridge.to_inbound_event(information)
        assert inbound.direct_user_interaction is False

        typed = await server._interaction_response_event(object(), inbound)

        assert typed is not None
        assert not isinstance(typed.payload, InteractionResponsePayload)
        assert typed.direct_user_interaction is True
        assert typed.execution is None
        assert typed.reply_target is None

    asyncio.run(run_case())


@pytest.mark.parametrize("continued, confirmation", [(False, False), (True, False), (True, True)])
def test_restart_restores_only_durably_delivered_qq_interaction(tmp_path, continued, confirmation) -> None:
    connector = _image_connector()
    run_id = new_run_id()
    interaction_id = new_wait_id()

    def incoming(number):
        info = connector.information_from_onebot_event(_private_text_event(number, "Message"))
        return connector.bridge.to_inbound_event(info)

    root = incoming(331)
    trigger = root
    if continued:
        answer = incoming(332)
        trigger = answer.model_copy(update={
            "event_type": EventType.INTERACTION_RESPONSE,
            "execution": None,
            "payload": InteractionResponsePayload(run_id=run_id, interaction_id=new_wait_id(),
                interaction_kind=InteractionKind.INPUT, content=answer.payload.content),
        })
        assert trigger.reply_target != root.reply_target

    item = (ResponseConfirmationRequestItem(interaction_id=interaction_id, subject="report", prompt="Proceed?")
            if confirmation else ResponseInputRequestItem(interaction_id=interaction_id, prompt="Which file?"))
    response = HubResponse(
        run_id=run_id, inbound_event_id=trigger.event_id, sequence=2 if continued else 1,
        kind=HubResponseKind.INTERACTION, reply_target=trigger.reply_target, items=[item],
    )
    pending = SimpleNamespace(
        interaction_id=interaction_id,
        kind=InteractionKind.CONFIRMATION if confirmation else InteractionKind.INPUT,
        expires_at=utc_now() + timedelta(minutes=5),
    )
    record = RunRecord(
        state=SimpleNamespace(
            run_id=run_id, pending_interaction=pending,
            status=HubRunStatus.WAITING_FOR_CONFIRMATION if confirmation else HubRunStatus.WAITING_FOR_INPUT,
        ),
        root_event=root, trigger_event=trigger, scheduling_key=scheduling_key_for_event(root),
    )
    delivered = SimpleNamespace(status=ResponseDeliveryStatus.PENDING, response=response)
    server = OneBotReverseWebSocketServer(
        connector=connector,
        settings_store=_settings_store(tmp_path, port=_free_port()),
        claim_responses=lambda **kwargs: (),
        ack_response=lambda response_id, **kwargs: None,
        nack_response=lambda response_id, **kwargs: None,
        list_waiting_runs=lambda: (record,),
        inspect_run_responses=lambda actual_run_id: (delivered,),
    )

    server._restore_delivered_interactions()
    assert server._pending_interactions == {}
    delivered.status = ResponseDeliveryStatus.DELIVERED
    server._restore_delivered_interactions()
    assert server._pending_interactions == {
        "qq:private:20002": [{
            "run_id": run_id, "interaction_id": interaction_id, "kind": pending.kind.value,
            "actor_id": "20002", "account_id": "30003",
        }]
    }
    # Old outboxes without onebot_account_id also have to follow the current trigger.
    assert server._interaction_delivery_account(response) == "30003"
    if continued:
        for mismatch in ({"run_id": new_run_id()}, {"inbound_event_id": root.event_id},
                         {"reply_target": root.reply_target}):
            delivered.response = response.model_copy(update=mismatch)
            server._restore_delivered_interactions()
            assert not server._pending_interactions
            assert server._interaction_delivery_account(delivered.response) is None
        delivered.response = response
        for raw_change in ({"self_id": 30004}, {"user_id": 20003}):
            altered = trigger.model_copy(update={"raw_payload": {**trigger.raw_payload, **raw_change}})
            record = replace(record, trigger_event=altered)
            server._restore_delivered_interactions()
            assert not server._pending_interactions


def test_listener_restart_restores_pending_interaction_from_sqlite(tmp_path) -> None:
    async def answer_login(websocket) -> None:
        login = json.loads(await asyncio.wait_for(websocket.recv(), timeout=2))
        assert login["action"] == "get_login_info"
        await websocket.send(json.dumps({
            "status": "ok", "retcode": 0, "data": {"user_id": 30003}, "echo": login["echo"],
        }))

    async def run_case() -> None:
        state_root = tmp_path / "runtime-state"
        settings = _image_settings_store(tmp_path, port=_free_port())
        connector = _image_connector()
        root_information = connector.information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "private",
                "message_id": 530,
                "user_id": 20002,
                "self_id": 30003,
                "sender": {"user_id": 20002, "nickname": "Tester"},
                "message": [{"type": "text", "data": {"text": "开始任务"}}],
            }
        )
        root_event = connector.bridge.to_inbound_event(root_information)
        first_state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(state_root))
        )
        first_state.start()
        first_delivery = ResponseDeliveryService(first_state.response_outbox)
        created = first_state.run_repository.register_event(
            root_event,
            scheduling_key=scheduling_key_for_event(root_event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        claimed = first_state.run_repository.claim_for_execution(
            created.run_id,
            generation=1,
            lease_id="sqlite-qq-wait",
        )
        pending = PendingInteraction(
            kind=InteractionKind.INPUT,
            requested_by_invocation_id=new_invocation_id(),
            prompt="请提供文件名",
            options=["报告.txt", "会议纪要.txt"],
            expires_at=utc_now() + timedelta(minutes=5),
        )
        first_state.run_repository.replace_state(
            created.run_id,
            expected_revision=claimed.state.revision,
            state=claimed.state.transition(
                HubRunStatus.WAITING_FOR_INPUT,
                pending_interaction=pending,
            ),
            generation=1,
            lease_id="sqlite-qq-wait",
        )
        interaction_response = HubResponse(
            run_id=created.run_id,
            inbound_event_id=root_event.event_id,
            sequence=first_state.run_repository.allocate_response_sequence(
                created.run_id
            ),
            kind=HubResponseKind.INTERACTION,
            reply_target=root_event.reply_target,
            items=[
                ResponseInputRequestItem(
                    interaction_id=pending.interaction_id,
                    prompt=pending.prompt,
                    options=pending.options,
                    expires_at=pending.expires_at,
                )
            ],
        )
        first_delivery.publish(
            interaction_response,
            emission_key=f"interaction:{pending.interaction_id}",
        )
        first_server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=settings,
            claim_responses=lambda **kwargs: first_delivery.claim(**kwargs),
            ack_response=lambda response_id, **kwargs: first_delivery.ack(
                response_id, **kwargs
            ),
            nack_response=lambda response_id, **kwargs: first_delivery.nack(
                response_id, **kwargs
            ),
            mark_response_publication_started=(
                lambda response_id, **kwargs: first_delivery.mark_publication_started(
                    response_id,
                    **kwargs,
                )
            ),
            mark_response_publication_uncertain=(
                lambda response_id, **kwargs: first_delivery.mark_publication_uncertain(
                    response_id,
                    **kwargs,
                )
            ),
            list_waiting_runs=first_state.run_repository.list_waiting,
            inspect_run_responses=first_delivery.inspect_run,
            poll_interval_seconds=0.02,
        )
        first_server.start(
            submit_event=lambda event: None,
            get_run=lambda run_id: first_state.run_repository.get(run_id).state,
        )
        try:
            port = first_server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await answer_login(ws)
                action = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert action["action"] == "send_private_msg"
                wire = action["params"]["message"]
                assert wire[0]["data"]["text"] == pending.prompt
                assert f"#{interaction_code(pending.interaction_id)}" in wire[1]["data"]["text"]
                assert "B. 会议纪要.txt" in wire[1]["data"]["text"]
                assert "系统提示" not in interaction_response.model_dump_json()
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9530},
                            "echo": action["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while (
                    first_delivery.inspect(interaction_response.response_id).status
                    != ResponseDeliveryStatus.DELIVERED
                    and asyncio.get_running_loop().time() < deadline
                ):
                    await asyncio.sleep(0.02)
                assert (
                    first_delivery.inspect(interaction_response.response_id).status
                    == ResponseDeliveryStatus.DELIVERED
                )
        finally:
            first_server.stop()
            first_state.stop()

        second_state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(state_root))
        )
        second_state.start()
        second_delivery = ResponseDeliveryService(second_state.response_outbox)
        submitted_events = []

        def submit_resumed(event):
            submitted_events.append(event)
            return second_state.run_repository.register_event(
                event,
                scheduling_key=scheduling_key_for_event(event),
                confirmation_policy=SameActorConfirmationPolicy(),
            )

        def no_new_model_admission():
            raise HubRuntimeError("test.no_new_model_admission", "Only the existing wait can accept this event")

        second_server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=settings,
            claim_responses=lambda **kwargs: second_delivery.claim(**kwargs),
            ack_response=lambda response_id, **kwargs: second_delivery.ack(
                response_id, **kwargs
            ),
            nack_response=lambda response_id, **kwargs: second_delivery.nack(
                response_id, **kwargs
            ),
            list_waiting_runs=second_state.run_repository.list_waiting,
            inspect_run_responses=second_delivery.inspect_run,
            capture_model_snapshot=no_new_model_admission,
            poll_interval_seconds=0.02,
        )
        second_server.start(
            submit_event=submit_resumed,
            get_run=lambda run_id: second_state.run_repository.get(run_id).state,
        )
        try:
            port = second_server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        {
                            "post_type": "message",
                            "message_type": "private",
                            "message_id": 531,
                            "user_id": 20002,
                            "self_id": 30003,
                            "sender": {"user_id": 20002, "nickname": "Tester"},
                            "message": [
                                {"type": "text", "data": {"text": f"#{interaction_code(pending.interaction_id)} A"}}
                            ],
                        }
                    )
                )
                await answer_login(ws)
                deadline = asyncio.get_running_loop().time() + 2
                while (
                    not submitted_events
                    and asyncio.get_running_loop().time() < deadline
                ):
                    await asyncio.sleep(0.02)
            assert len(submitted_events) == 1
            typed = submitted_events[0]
            assert isinstance(typed.payload, InteractionResponsePayload)
            assert typed.payload.run_id == created.run_id
            assert typed.payload.interaction_id == pending.interaction_id
            assert typed.payload.content[0].text == "报告.txt"
            assert typed.payload.reply_text == f"#{interaction_code(pending.interaction_id)} A"
            assert second_state.run_repository.get(created.run_id).state.status == (
                HubRunStatus.QUEUED
            )
        finally:
            second_server.stop()
            second_state.stop()

    asyncio.run(run_case())


def test_qq_confirmation_parser_requires_an_explicit_decision() -> None:
    assert parse_confirmation_reply("确认").decision == InteractionDecision.ACCEPTED
    assert parse_confirmation_reply("取消").decision == InteractionDecision.CANCELLED
    assert parse_confirmation_reply("我再想想") is None


def test_qq_interaction_controls_share_one_message_and_quote_checks_sent_body(tmp_path) -> None:
    async def run_case() -> None:
        connector = NapCatQQConnector(settings=NapCatQQSettings(
            segmentation=NapCatSegmentationConfig(enabled=True, only_llm_result=False, text_threshold=3),
        ))
        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **_: (), ack_response=lambda *_args, **_: None, nack_response=lambda *_args, **_: None,
        )
        first, second = new_wait_id(), new_wait_id()
        first_run, second_run = new_run_id(), new_run_id()
        server._get_run = lambda run_id: SimpleNamespace(
            status=HubRunStatus.WAITING_FOR_CONFIRMATION,
            pending_interaction=SimpleNamespace(interaction_id=first if run_id == first_run else second, expires_at=None),
        )
        persona_text = "我想整理报告。\n我只会检查报告目录，因为需要确认哪些文件受影响。"
        response = HubResponse(
            run_id=second_run, inbound_event_id=new_event_id(), sequence=1,
            kind=HubResponseKind.INTERACTION,
            reply_target=ReplyTarget(
                adapter=connector.connector_id, instance_id=connector.runtime_instance_id,
                address={"scope": "group", "group_id": "10001", "actor_id": "20002"},
                metadata={"onebot_account_id": "30003"},
            ),
            items=[ResponseConfirmationRequestItem(interaction_id=second, prompt=persona_text, subject="整理报告")],
        )
        action = connector.bridge.response_to_output_action(response)
        platform_message, = connector.onebot_actions_from_output(action)
        wire = platform_message["params"]["message"]
        assert [segment["type"] for segment in wire] == ["text", "text"]
        assert wire[0]["data"]["text"] == persona_text
        assert "A. 同意" in wire[1]["data"]["text"] and "B. 拒绝" in wire[1]["data"]["text"]
        assert "系统提示" not in response.model_dump_json() and "系统提示" not in action.model_dump_json()

        delivery = ResponseDelivery(
            response=response, emission_key="interaction:approval", status=ResponseDeliveryStatus.LEASED,
            attempt_count=1, consumer_id="napcat.qq.main.onebot", lease_id="approval-wire",
            lease_expires_at=utc_now() + timedelta(seconds=30),
        )
        server._pending_interactions["qq:group:10001"] = [{
            "run_id": first_run, "interaction_id": first, "kind": "confirmation",
            "actor_id": "20002", "account_id": "30003",
        }]
        server._remember_delivered_interaction(delivery, message_id=700, message_digest=private_reply_body_digest(wire))
        code = interaction_code(second)

        def event(message, *, user=20002, account=30003, group=10001):
            return connector.bridge.to_inbound_event(connector.information_from_onebot_event({
                "post_type": "message", "message_type": "group", "message_id": 701,
                "user_id": user, "self_id": account, "group_id": group, "message": message,
            }))

        def text(value):
            return {"type": "text", "data": {"text": value}}

        context = _verified_interaction_context()
        raw_quote = {"message_type": "group", "group_id": 10001, "user_id": 30003,
                     "self_id": 30003, "message_id": 700, "message": wire}
        requests = []

        async def request(action, params, **_):
            requests.append((action, params))
            return raw_quote

        context.request = request
        for unrelated in (
            event([text("好的")]),
            event([text(f"#{code} A")], user=20004),
            event([text(f"#{code} A")], account=30004),
            event([text(f"#{code} A")], group=10002),
            event([{"type": "reply", "data": {"id": "999"}}, text("好的")]),
            event([{"type": "reply", "data": {"id": "700"}}, text(f"#{interaction_code(first)} A")]),
        ):
            assert await server._interaction_response_event(None, unrelated, read_context=context) is unrelated
        assert requests == []

        approved = await server._interaction_response_event(None, event([text(f"#{code} 同意：只检查一份")]), read_context=context)
        assert approved.payload.run_id == second_run
        assert approved.payload.decision == InteractionDecision.ACCEPTED
        assert approved.payload.decision_feedback == "只检查一份"
        assert approved.payload.reply_text == f"#{code} 同意：只检查一份"

        reply = event([{"type": "reply", "data": {"id": "700"}}, text("B：先等报告完成")])
        rejected = await server._interaction_response_event(None, reply, read_context=context)
        assert rejected.payload.decision == InteractionDecision.REJECTED
        assert rejected.payload.decision_feedback == "先等报告完成"
        assert requests == [("get_msg", {"message_id": 700})]
        assert "系统提示" not in rejected.model_dump_json()
        memory_content = LegacyInboundEventAdapter().adapt(rejected).model_dump_json()
        assert "B：先等报告完成" in memory_content and "系统提示" not in memory_content

        raw_quote["message"] = [text("另一条消息")]
        wrong_quote = await server._interaction_response_event(None, reply, read_context=context)
        assert not isinstance(wrong_quote.payload, InteractionResponsePayload)
        raw_quote["message"] = [text("".join(segment["data"]["text"] for segment in wire))]
        reader = ReplyReader(materialize=None)
        excerpt, quoted = await reader.read(raw_quote, 700, "30003", 701, authored_by_bot=True)
        assert excerpt == persona_text
        assert "系统提示" not in quoted[0].model_dump_json()

    asyncio.run(run_case())


def test_onebot_send_timeout_is_publication_uncertain(tmp_path) -> None:
    async def run_case() -> None:
        nacked = []
        publication_started = []
        publication_uncertain = []
        errors: list[dict[str, object]] = []

        class Recorder:
            @staticmethod
            def record_error(**payload) -> None:
                errors.append(payload)

        delivery = _delivery()
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: nacked.append(
                (response_id, kwargs)
            ),
            mark_response_publication_started=lambda response_id, **kwargs: (
                publication_started.append((response_id, kwargs))
            ),
            mark_response_publication_uncertain=lambda response_id, **kwargs: (
                publication_uncertain.append((response_id, kwargs))
            ),
            recorder=Recorder(),
            action_timeout_seconds=0.01,
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                assert json.loads(serialized)["action"] == "send_private_msg"

        server._loop = asyncio.get_running_loop()
        await server._deliver_response(WebSocket(), delivery)

        assert nacked == []
        assert publication_started == [
            (
                delivery.response.response_id,
                {
                    "consumer_id": "napcat.qq.main.onebot",
                    "lease_id": delivery.lease_id,
                },
            )
        ]
        assert publication_uncertain == [
            (
                delivery.response.response_id,
                {
                    "consumer_id": "napcat.qq.main.onebot",
                    "lease_id": delivery.lease_id,
                    "error_code": "onebot_publication_uncertain_timeout",
                },
            )
        ]
        assert errors[-1]["name"] == "onebot.response.publication_uncertain"
        assert errors[-1]["payload"]["reason"] == "action_response_timeout"

    asyncio.run(run_case())


def test_onebot_transport_exception_after_publication_is_never_requeued(tmp_path) -> None:
    async def run_case() -> None:
        repository = InMemoryResponseOutboxRepository()
        response_delivery = ResponseDeliveryService(repository)
        observed = []
        response_delivery.bind_result_observer(observed.append)
        source = _delivery().response
        response_delivery.publish(source, emission_key="final:publication-exception")
        delivery = response_delivery.claim(
            adapter="napcat.qq.main",
            instance_id="napcat-main",
            consumer_id="napcat.qq.main.onebot",
            lease_seconds=1,
        )[0]
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: response_delivery.ack(
                response_id,
                **kwargs,
            ),
            nack_response=lambda response_id, **kwargs: response_delivery.nack(
                response_id,
                **kwargs,
            ),
            mark_response_publication_started=(
                lambda response_id, **kwargs: response_delivery.mark_publication_started(
                    response_id,
                    **kwargs,
                )
            ),
            mark_response_publication_uncertain=(
                lambda response_id, **kwargs: response_delivery.mark_publication_uncertain(
                    response_id,
                    **kwargs,
                )
            ),
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                assert json.loads(serialized)["action"] == "send_private_msg"
                raise OSError("connection dropped during send")

        server._loop = asyncio.get_running_loop()
        await server._deliver_response(WebSocket(), delivery)

        result = response_delivery.inspect(source.response_id)
        assert result.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
        assert result.error_code == "onebot_send_OSError"
        assert result.terminal_at is not None
        assert response_delivery.claim(
            adapter="napcat.qq.main",
            instance_id="napcat-main",
            consumer_id="replacement",
        ) == ()
        assert observed == [result]

    asyncio.run(run_case())


_SEND_PUBLICATION_CASES = [
    pytest.param(
        {"status": "ok", "retcode": 0, "data": {"message_id": 19}},
        "ack", None, id="complete-ack",
    ),
    pytest.param(
        {"status": "failed", "retcode": 100, "data": {}},
        "rejection", "onebot_retcode_100", id="explicit-rejection",
    ),
    pytest.param(
        {"status": "ok", "retcode": 0, "data": {}},
        "uncertain", "onebot_message_id_missing", id="missing-id",
    ),
    pytest.param(
        {"status": "ok", "retcode": 0, "data": {"message_id": True}},
        "uncertain", "onebot_message_id_missing", id="malformed-id",
    ),
    pytest.param(
        {"status": "failed", "retcode": 0, "data": {"message_id": 19}},
        "uncertain", "onebot_publication_uncertain_response", id="contradictory-ack",
    ),
]


@pytest.mark.parametrize("onebot_result,outcome,error_code", _SEND_PUBLICATION_CASES)
def test_onebot_reply_settles_from_publication_evidence(tmp_path, onebot_result, outcome, error_code) -> None:
    async def run_case() -> None:
        response_delivery = ResponseDeliveryService(InMemoryResponseOutboxRepository())
        source = _delivery().response
        response_delivery.publish(source, emission_key="final:publication-evidence")
        delivery = response_delivery.claim(
            adapter="napcat.qq.main", instance_id="napcat-main",
            consumer_id="napcat.qq.main.onebot",
        )[0]
        sent = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=8765),
            claim_responses=lambda **kwargs: (),
            ack_response=response_delivery.ack,
            nack_response=response_delivery.nack,
            mark_response_publication_started=response_delivery.mark_publication_started,
            mark_response_publication_uncertain=response_delivery.mark_publication_uncertain,
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                payload = json.loads(serialized)
                sent.append(payload["action"])
                await server._handle_message(self, json.dumps({**onebot_result, "echo": payload["echo"]}))

        server._loop = asyncio.get_running_loop()
        await server._deliver_response(WebSocket(), delivery)

        result = response_delivery.inspect(source.response_id)
        assert result.status == {
            "ack": ResponseDeliveryStatus.DELIVERED,
            "rejection": ResponseDeliveryStatus.DEAD_LETTER,
            "uncertain": ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
        }[outcome]
        assert result.error_code == error_code
        assert result.terminal_at is not None
        assert not response_delivery.claim(
            adapter="napcat.qq.main", instance_id="napcat-main", consumer_id="replacement",
        )
        assert sent == ["send_private_msg"]
        assert server._pending_echo == {}

    asyncio.run(run_case())


@pytest.mark.parametrize(("mode", "expected"), [
    ("ok", ResponseDeliveryStatus.DELIVERED),
    ("changed", ResponseDeliveryStatus.DEAD_LETTER),
    ("no_account", ResponseDeliveryStatus.DEAD_LETTER),
    ("missing_echo_id", ResponseDeliveryStatus.PUBLICATION_UNCERTAIN),
])
def test_public_media_sends_only_owned_attachment_to_bound_qq_and_waits_for_actual_receipt(tmp_path, mode, expected):
    async def run_case():
        root = tmp_path.resolve()
        intended = b"fixture-image-bytes"
        attachment_id = new_attachment_id()
        path = root / f"{attachment_id}.png"
        path.write_bytes(b"?" * len(intended) if mode == "changed" else intended)
        attachment = AttachmentReference(attachment_id=attachment_id, media_type=AttachmentMediaType.IMAGE,
            mime_type="image/png", size_bytes=len(intended), filename="test.png",
            locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(path), temporary=True)],
            metadata={PUBLIC_MEDIA_ATTACHMENT: sha256(intended).hexdigest()})
        original = _delivery().response
        source = original.model_copy(update={"items": [ResponseAttachmentItem(attachment=attachment)],
            "reply_target": original.reply_target.model_copy(update={"metadata": {
                **original.reply_target.metadata, "onebot_account_id": "55555" if mode != "no_account" else "",
            }})})
        outbox = ResponseDeliveryService(InMemoryResponseOutboxRepository())
        outbox.publish(source, emission_key="progress:public-media")
        delivery, = outbox.claim(adapter="napcat.qq.main", instance_id="napcat-main", consumer_id="napcat.qq.main.onebot")
        server = OneBotReverseWebSocketServer(connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=8765), artifact_dir=root, claim_responses=lambda **kwargs: (),
            ack_response=outbox.ack, nack_response=outbox.nack,
            mark_response_publication_started=outbox.mark_publication_started,
            mark_response_publication_uncertain=outbox.mark_publication_uncertain)
        verified = []

        def live_account(socket, account):
            verified.append(account)
            return _verified_interaction_context()

        server._quote_read_context = live_account
        sent = []

        class WebSocket:
            async def send(self, raw):
                payload = json.loads(raw)
                sent.append(payload)
                await server._handle_message(self, json.dumps({"status": "ok", "retcode": 0,
                    "data": {} if mode == "missing_echo_id" else {"message_id": 19}, "echo": payload["echo"]}))

        server._loop = asyncio.get_running_loop()
        await server._deliver_response(WebSocket(), delivery)
        assert outbox.inspect(source.response_id).status == expected
        if mode in {"ok", "missing_echo_id"}:
            assert verified == ["55555"] and len(sent) == 1 and sent[0]["action"] == "send_private_msg"
            assert sent[0]["params"]["message"] == [{"type": "image", "data": {"file": str(path)}}]
        else:
            assert not verified and not sent

    asyncio.run(run_case())


@pytest.mark.parametrize("onebot_result,outcome,error_code", _SEND_PUBLICATION_CASES)
def test_onebot_outbound_settles_from_publication_evidence(tmp_path, onebot_result, outcome, error_code) -> None:
    async def run_case() -> None:
        settled: list[dict[str, object]] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=8765),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            begin_outbound=lambda intent_id, **kwargs: SimpleNamespace(
                status=OutboundIntentStatus.SENDING
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: None,
            settle_outbound=lambda intent_id, **kwargs: settled.append(
                {"intent_id": intent_id, **kwargs}
            ),
        )
        intent = SimpleNamespace(
            intent_id="out_" + "a" * 32,
            connector_id="napcat.qq.main",
            physical_target={
                "scope": "direct",
                "user_id": "10001",
                "origin_session_id": "qq-session-1",
                "workspace_id": "workspace-1",
            },
            text="hello",
            lease_id="outlease-1",
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                payload = json.loads(serialized)
                assert payload["action"] == "send_private_msg"
                await server._handle_message(self, json.dumps({**onebot_result, "echo": payload["echo"]}))

        server._loop = asyncio.get_running_loop()
        await server._deliver_outbound_intent(WebSocket(), intent)

        assert len(settled) == 1
        assert settled[0]["status"] == {
            "ack": OutboundIntentStatus.ACKED,
            "rejection": OutboundIntentStatus.FAILED,
            "uncertain": OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }[outcome]
        assert settled[0]["error_code"] == error_code
        receipts = settled[0]["segments"]
        assert len(receipts) == 1
        assert receipts[0].status == {
            "ack": OutboundSegmentStatus.ACKED,
            "rejection": OutboundSegmentStatus.FAILED,
            "uncertain": OutboundSegmentStatus.PUBLICATION_UNCERTAIN,
        }[outcome]
        assert receipts[0].platform_receipt_id == ("19" if outcome == "ack" else None)
        assert receipts[0].crossed_send_boundary is True
        assert server._pending_echo == {}

    asyncio.run(run_case())


def test_outbound_intent_does_not_send_when_latest_authority_denies(tmp_path) -> None:
    async def run_case() -> None:
        sent = []
        settled = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            begin_outbound=lambda intent_id, **kwargs: SimpleNamespace(
                status=OutboundIntentStatus.FAILED
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: None,
            settle_outbound=lambda intent_id, **kwargs: settled.append(
                {"intent_id": intent_id, **kwargs}
            ),
        )
        intent = SimpleNamespace(
            intent_id="out_" + "9" * 32,
            connector_id="napcat.qq.main",
            physical_target={"scope": "direct", "user_id": "10001"},
            text="must not send",
            lease_id="outlease-denied",
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                sent.append(serialized)

        server._loop = asyncio.get_running_loop()
        await server._deliver_outbound_intent(WebSocket(), intent)

        assert sent == []
        assert settled == []
        assert server._pending_echo == {}

    asyncio.run(run_case())


@pytest.mark.parametrize("prepare_mode", ["empty", "error"])
def test_outbound_prepare_failure_settles_lease_without_crossing_send_boundary(
    tmp_path,
    prepare_mode,
) -> None:
    async def run_case() -> None:
        begun = []
        leased_settlements: list[dict[str, object]] = []
        sending_settlements = []
        connector = NapCatQQConnector()

        def prepare(_action):
            if prepare_mode == "error":
                raise ValueError("invalid outbound action")
            return []

        connector.onebot_actions_from_output = prepare
        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            begin_outbound=lambda intent_id, **kwargs: (
                begun.append(intent_id)
                or SimpleNamespace(status=OutboundIntentStatus.SENDING)
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: leased_settlements.append(
                {"intent_id": intent_id, **kwargs}
            ),
            settle_outbound=lambda intent_id, **kwargs: sending_settlements.append(
                {"intent_id": intent_id, **kwargs}
            ),
        )
        intent = SimpleNamespace(
            intent_id="out_" + "b" * 32,
            connector_id="napcat.qq.main",
            physical_target={"scope": "direct", "user_id": "10001"},
            text="hello",
            lease_id="outlease-prepare",
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                raise AssertionError(f"unexpected send: {serialized}")

        server._loop = asyncio.get_running_loop()
        await server._deliver_outbound_intent(WebSocket(), intent)

        assert begun == []
        assert sending_settlements == []
        receipt = leased_settlements[0]["segments"][0]
        assert receipt.status == OutboundSegmentStatus.FAILED
        assert receipt.crossed_send_boundary is False
        assert server._pending_echo == {}

    asyncio.run(run_case())


def test_outbound_send_exception_is_uncertain_and_cleans_echo(tmp_path) -> None:
    async def run_case() -> None:
        begun = []
        settled: list[dict[str, object]] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            begin_outbound=lambda intent_id, **kwargs: (
                begun.append(intent_id)
                or SimpleNamespace(status=OutboundIntentStatus.SENDING)
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: None,
            settle_outbound=lambda intent_id, **kwargs: settled.append(
                {"intent_id": intent_id, **kwargs}
            ),
        )
        intent = SimpleNamespace(
            intent_id="out_" + "c" * 32,
            connector_id="napcat.qq.main",
            physical_target={"scope": "direct", "user_id": "10001"},
            text="hello",
            lease_id="outlease-send",
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                del serialized
                raise ConnectionError("connection closed during send")

        server._loop = asyncio.get_running_loop()
        await server._deliver_outbound_intent(WebSocket(), intent)

        assert begun == [intent.intent_id]
        assert settled[0]["status"] == OutboundIntentStatus.PUBLICATION_UNCERTAIN
        receipt = settled[0]["segments"][0]
        assert receipt.status == OutboundSegmentStatus.PUBLICATION_UNCERTAIN
        assert receipt.crossed_send_boundary is True
        assert server._pending_echo == {}

    asyncio.run(run_case())


def test_outbound_receipt_timeout_cleans_echo(tmp_path) -> None:
    async def run_case() -> None:
        settled: list[dict[str, object]] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            begin_outbound=lambda intent_id, **kwargs: SimpleNamespace(
                status=OutboundIntentStatus.SENDING
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: None,
            settle_outbound=lambda intent_id, **kwargs: settled.append(
                {"intent_id": intent_id, **kwargs}
            ),
            action_timeout_seconds=0.01,
        )
        intent = SimpleNamespace(
            intent_id="out_" + "d" * 32,
            connector_id="napcat.qq.main",
            physical_target={"scope": "direct", "user_id": "10001"},
            text="hello",
            lease_id="outlease-timeout",
        )

        class WebSocket:
            async def send(self, serialized: str) -> None:
                del serialized

        server._loop = asyncio.get_running_loop()
        await server._deliver_outbound_intent(WebSocket(), intent)

        assert settled[0]["status"] == OutboundIntentStatus.PUBLICATION_UNCERTAIN
        assert settled[0]["error_code"] == "onebot_publication_uncertain_timeout"
        assert server._pending_echo == {}

    asyncio.run(run_case())


def test_onebot_voice_is_resolved_and_transcribed_before_submit(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []
        wav = tmp_path / "voice.wav"
        wav.write_bytes(_empty_wav())

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            transcribe_audio=lambda path, channel, model: "你好，北辰",
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        {
                            "post_type": "message",
                            "message_type": "private",
                            "message_id": 502,
                            "user_id": 20002,
                            "self_id": 30003,
                            "sender": {"user_id": 20002, "nickname": "Tester"},
                            "message": [
                                {"type": "record", "data": {"file": "voice.amr"}}
                            ],
                        }
                    )
                )
                action = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert action["action"] == "get_record"
                assert action["params"]["out_format"] == "wav"
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"file": str(wav)},
                            "echo": action["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert accepted
            assert accepted[0].payload.content[0].text == "你好，北辰"
            assert (
                accepted[0].metadata["standard_information"]["input_modality"]
                == "voice"
            )
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_voice_uses_exported_base64_without_host_cache_root(tmp_path) -> None:
    async def run_case() -> None:
        accepted = []
        transcribed_paths: list[Path] = []
        artifact_dir = tmp_path / "artifacts"
        artifact_dir.mkdir()
        settings_store = _speech_settings_store(tmp_path, port=_free_port())
        settings_store.update(
            {
                "speech": {
                    "stt_enabled": True,
                    "record_allowed_roots": [],
                }
            }
        )

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        def transcribe(path, channel, model):
            del channel, model
            materialized = Path(path)
            transcribed_paths.append(materialized)
            assert materialized.parent == artifact_dir
            assert materialized.is_file()
            return "来自 Docker NapCat 的语音"

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=settings_store,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            transcribe_audio=transcribe,
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
        )
        server.start(submit_event=submit_event, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                await ws.send(
                    json.dumps(
                        {
                            "post_type": "message",
                            "message_type": "private",
                            "message_id": 5021,
                            "user_id": 20002,
                            "self_id": 30003,
                            "sender": {"user_id": 20002, "nickname": "Tester"},
                            "message": [
                                {"type": "record", "data": {"file": "voice.amr"}}
                            ],
                        }
                    )
                )
                action = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert action["action"] == "get_record"
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {
                                "file": (
                                    "/app/.config/QQ/nt_data/Ptt/"
                                    "voice.amr.wav"
                                ),
                                "base64": base64.b64encode(_empty_wav()).decode(
                                    "ascii"
                                ),
                            },
                            "echo": action["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not accepted and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert accepted
            assert accepted[0].payload.content[0].text == "来自 Docker NapCat 的语音"
            assert transcribed_paths
            assert not transcribed_paths[0].exists()
            assert list(artifact_dir.iterdir()) == []
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_disabled_stt_keeps_regular_audio_file_and_uses_one_internal_hint(
    tmp_path,
) -> None:
    async def run_case() -> None:
        accepted = []

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            transcribe_audio=lambda *args: pytest.fail("disabled STT must not run"),
            artifact_dir=tmp_path / "artifacts",
        )
        server._submit_event = submit_event

        async def export_file(websocket, action, **kwargs):
            assert action["action"] == "get_file"
            return {"data": {"base64": base64.b64encode(b"ordinary audio bytes").decode("ascii")}}

        server._request_onebot_action = export_file

        class NoActionWebSocket:
            async def send(self, serialized: str) -> None:
                del serialized
                raise AssertionError("disabled STT must not request get_record")

        event = _private_text_event(503, "请处理这个文件")
        event["message"] = [
            {"type": "text", "data": {"text": "请处理这个文件"}},
            {"type": "record", "data": {"file": "voice.amr"}},
            {
                "type": "file",
                "data": {
                    "file": "regular-audio.wav", "name": "regular-audio.wav",
                    "file_size": len(b"ordinary audio bytes"),
                },
            },
        ]

        assert await server._process_event(NoActionWebSocket(), event)
        assert len(accepted) == 1
        standard = accepted[0].metadata["standard_information"]
        assert [part["part_type"] for part in standard["payload_parts"]] == [
            "text",
            "file",
            "system_hint",
        ]
        assert standard["input_modality"] is None
        assert standard["tool_hint"] == "file_reader_possible"
        hint = standard["payload_parts"][-1]
        assert hint["content"] == (
            "内部信息：已收到 QQ 语音，但语音识别未启用，无法读取其内容。"
        )
        assert hint["metadata"] == {
            "source": "onebot_media_preprocessing",
            "code": "speech_stt_disabled",
        }
        assert standard["metadata"]["media_preprocessing"] == [
            {
                "source": "onebot_media_preprocessing",
                "code": "speech_stt_disabled",
            }
        ]

    asyncio.run(run_case())


def test_onebot_failed_stt_degrades_to_one_internal_hint_without_duplicate_event(
    tmp_path,
) -> None:
    async def run_case() -> None:
        accepted = []
        errors = []

        def submit_event(event):
            accepted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            transcribe_audio=lambda *args: pytest.fail("failed export must not transcribe"),
            recorder=SimpleNamespace(
                record_error=lambda **kwargs: errors.append(kwargs),
                record_process_event=lambda payload: None,
            ),
        )
        server._submit_event = submit_event

        async def failed_record_export(websocket, action):
            del websocket, action
            raise RuntimeError("record cache unavailable")

        server._request_onebot_action = failed_record_export
        event = _private_text_event(504, "voice")
        event["message"] = [{"type": "record", "data": {"file": "voice.amr"}}]

        assert await server._process_event(object(), event)
        assert len(accepted) == 1
        standard = accepted[0].metadata["standard_information"]
        assert [part["part_type"] for part in standard["payload_parts"]] == [
            "system_hint"
        ]
        assert standard["payload_parts"][0]["content"] == (
            "内部信息：已收到 QQ 语音，但转录失败，无法读取其内容。"
        )
        assert standard["input_modality"] is None
        assert standard["metadata"]["media_preprocessing"] == [
            {
                "source": "onebot_media_preprocessing",
                "code": "speech_transcription_failed",
            }
        ]
        assert any(
            error["name"] == "onebot.speech.transcription_failed"
            for error in errors
        )

    asyncio.run(run_case())


def test_product_listener_handles_text_image_record_and_persists_receipt(
    tmp_path,
) -> None:
    async def run_case() -> None:
        cache_root = tmp_path / "napcat-cache"
        artifact_dir = tmp_path / "artifacts"
        cache_root.mkdir()
        artifact_dir.mkdir()
        exported_image = cache_root / "composite-image.bin"
        exported_image.write_bytes(b"\x89PNG\r\n\x1a\n" + b"composite-image")
        exported_record = cache_root / "composite-record.wav"
        exported_record.write_bytes(_empty_wav())
        port = _free_port()
        store = _speech_settings_store(tmp_path, port=port)
        store.update(
            {
                "media": {
                    "image_allowed_roots": [str(cache_root)],
                    "max_inline_bytes": 1024 * 1024,
                }
            }
        )
        runtime_ref: dict[str, BeichenHubRuntime] = {}

        class Processor:
            event = None
            run_id = None

            def process(self, context):
                self.event = context.trigger_event
                self.run_id = context.run_state.run_id
                context.publish(
                    HubResponseKind.FINAL,
                    [ResponseTextItem(text="综合消息已收到")],
                )
                return RunDirective(kind=RunDirectiveKind.COMPLETE)

        processor = Processor()
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=store,
            claim_responses=lambda **kwargs: runtime_ref["runtime"].claim_responses(
                **kwargs
            ),
            ack_response=lambda response_id, **kwargs: runtime_ref[
                "runtime"
            ].ack_response(response_id, **kwargs),
            nack_response=lambda response_id, **kwargs: runtime_ref[
                "runtime"
            ].nack_response(response_id, **kwargs),
            mark_response_publication_started=lambda response_id, **kwargs: runtime_ref[
                "runtime"
            ]._response_delivery.mark_publication_started(response_id, **kwargs),
            mark_response_publication_uncertain=lambda response_id, **kwargs: runtime_ref[
                "runtime"
            ]._response_delivery.mark_publication_uncertain(response_id, **kwargs),
            transcribe_audio=lambda path, channel, model: "复合语音内容",
            artifact_dir=artifact_dir,
            poll_interval_seconds=0.02,
            action_timeout_seconds=2,
        )
        runtime = BeichenHubRuntime(
            processor=processor,
            config=HubRuntimeConfig(
                worker_threads=1,
                coordinator_interval_seconds=0.005,
            ),
            event_sources=(server,),
        )
        runtime_ref["runtime"] = runtime
        runtime.start()
        try:
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                deadline = asyncio.get_running_loop().time() + 2
                while (
                    server.health()["connected_clients"] != 1
                    and asyncio.get_running_loop().time() < deadline
                ):
                    await asyncio.sleep(0.01)
                assert server.health()["connected_clients"] == 1
                await ws.send(
                    json.dumps(
                        {
                            "post_type": "message",
                            "message_type": "private",
                            "message_id": 520,
                            "user_id": 20002,
                            "self_id": 30003,
                            "sender": {"user_id": 20002, "nickname": "Tester"},
                            "message": [
                                {"type": "text", "data": {"text": "请处理"}},
                                {
                                    "type": "image",
                                    "data": {"file": "composite-image-key", "file_size": exported_image.stat().st_size},
                                },
                                {
                                    "type": "record",
                                    "data": {"file": "composite-record.amr"},
                                },
                                {"type": "text", "data": {"text": "谢谢"}},
                            ],
                        }
                    )
                )
                seen_actions: list[str] = []
                while "send_private_msg" not in seen_actions:
                    action = json.loads(await asyncio.wait_for(ws.recv(), timeout=3))
                    seen_actions.append(action["action"])
                    if action["action"] == "get_image":
                        data = {"file": str(exported_image)}
                    elif action["action"] == "get_record":
                        assert action["params"]["out_format"] == "wav"
                        data = {"file": str(exported_record)}
                    elif action["action"] == "send_private_msg":
                        assert action["params"]["user_id"] == 20002
                        assert action["params"]["message"] == [
                            {
                                "type": "text",
                                "data": {"text": "综合消息已收到"},
                            }
                        ]
                        data = {"message_id": 9520}
                    else:
                        raise AssertionError(f"unexpected OneBot action: {action}")
                    await ws.send(
                        json.dumps(
                            {
                                "status": "ok",
                                "retcode": 0,
                                "data": data,
                                "echo": action["echo"],
                            }
                        )
                    )
                assert seen_actions == [
                    "get_image",
                    "get_record",
                    "send_private_msg",
                ]

                deadline = asyncio.get_running_loop().time() + 2
                while (
                    (
                        processor.run_id is None
                        or runtime.inspect_run_responses(processor.run_id)[-1].status
                        != ResponseDeliveryStatus.DELIVERED
                    )
                    and asyncio.get_running_loop().time() < deadline
                ):
                    await asyncio.sleep(0.02)

            assert processor.event is not None
            content = processor.event.payload.content
            assert [part.kind for part in content] == [
                "text",
                "attachment",
                "text",
                "text",
            ]
            assert content[0].text == "请处理"
            assert content[2].text == "复合语音内容"
            assert content[3].text == "谢谢"
            assert Path(content[1].attachment.locators[0].value).parent == artifact_dir
            assert runtime.get_run(processor.run_id).status == HubRunStatus.COMPLETED
            deliveries = runtime.inspect_run_responses(processor.run_id)
            assert deliveries[-1].status == ResponseDeliveryStatus.DELIVERED
            assert deliveries[-1].response.items[0].text == "综合消息已收到"
        finally:
            runtime.stop()

    asyncio.run(run_case())


def test_onebot_final_reply_can_send_text_and_inline_tts(tmp_path) -> None:
    async def run_case() -> None:
        acked = []
        events = []
        delivery = _delivery()
        pending = [delivery]
        wav = tmp_path / "reply.wav"
        wav.write_bytes(_empty_wav())

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: ((pending.pop(0),) if pending else ()),
            ack_response=lambda response_id, **kwargs: acked.append(
                (response_id, kwargs)
            ),
            nack_response=lambda response_id, **kwargs: None,
            mark_response_publication_started=lambda response_id, **kwargs: None,
            mark_response_publication_uncertain=lambda response_id, **kwargs: None,
            synthesize_text=lambda text, channel, model, voice, fmt: str(wav),
            recorder=SimpleNamespace(
                record_process_event=lambda payload: events.append(payload),
                record_error=lambda **kwargs: None,
            ),
            poll_interval_seconds=0.02,
            action_timeout_seconds=2,
        )
        server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                text_payload = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert text_payload["params"]["message"] == [
                    {
                        "type": "text",
                        "data": {"text": "hello qq"},
                    }
                ]
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9002},
                            "echo": text_payload["echo"],
                        }
                    )
                )
                voice_payload = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert voice_payload["params"]["message"][0]["type"] == "record"
                assert len(voice_payload["params"]["message"]) == 1
                record = voice_payload["params"]["message"][0]
                assert record["data"]["file"].startswith("base64://")
                assert base64.b64decode(
                    record["data"]["file"][len("base64://") :],
                    validate=True,
                ) == _empty_wav()
                assert str(wav.resolve()) not in json.dumps(
                    voice_payload,
                    ensure_ascii=False,
                )
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9003},
                            "echo": voice_payload["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not acked and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert acked == [
                (
                    delivery.response.response_id,
                    {
                        "consumer_id": "napcat.qq.main.onebot",
                        "lease_id": delivery.lease_id,
                        "output_modality": OutputDeliveryModality.TEXT_AND_VOICE,
                    },
                )
            ]
            assert not wav.exists()
            sending = [
                item
                for item in events
                if item.get("event") == "onebot.response.sending"
            ]
            assert len(sending) == 2
            traced_file = sending[1]["onebot_action"]["params"]["message"][0][
                "data"
            ]["file"]
            assert traced_file.startswith("base64://<redacted:")
            assert record["data"]["file"] not in json.dumps(
                sending,
                ensure_ascii=False,
            )
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_final_reply_with_tts_without_dual_output_sends_voice_only(
    tmp_path,
) -> None:
    async def run_case() -> None:
        acked = []
        delivery = _delivery()
        wav = tmp_path / "reply.wav"
        wav.write_bytes(_empty_wav())

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(
                tmp_path,
                port=_free_port(),
                tts_dual_output=False,
            ),
            claim_responses=lambda **kwargs: (delivery,),
            ack_response=lambda response_id, **kwargs: acked.append(
                (response_id, kwargs)
            ),
            nack_response=lambda response_id, **kwargs: None,
            mark_response_publication_started=lambda response_id, **kwargs: None,
            mark_response_publication_uncertain=lambda response_id, **kwargs: None,
            synthesize_text=lambda text, channel, model, voice, fmt: str(wav),
            poll_interval_seconds=0.02,
            action_timeout_seconds=2,
        )
        server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                payload = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert [part["type"] for part in payload["params"]["message"]] == [
                    "record"
                ]
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9004},
                            "echo": payload["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not acked and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert acked == [
                (
                    delivery.response.response_id,
                    {
                        "consumer_id": "napcat.qq.main.onebot",
                        "lease_id": delivery.lease_id,
                        "output_modality": OutputDeliveryModality.VOICE,
                    },
                )
            ]
            assert not wav.exists()
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_final_reply_without_tts_sends_text_only(tmp_path) -> None:
    async def run_case() -> None:
        acked = []
        delivery = _delivery()
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (delivery,),
            ack_response=lambda response_id, **kwargs: acked.append(
                (response_id, kwargs)
            ),
            nack_response=lambda response_id, **kwargs: None,
            mark_response_publication_started=lambda response_id, **kwargs: None,
            mark_response_publication_uncertain=lambda response_id, **kwargs: None,
            poll_interval_seconds=0.02,
            action_timeout_seconds=2,
        )
        server.start(submit_event=lambda event: None, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws") as ws:
                payload = json.loads(await asyncio.wait_for(ws.recv(), timeout=2))
                assert payload["params"]["message"] == [
                    {
                        "type": "text",
                        "data": {"text": "hello qq"},
                    }
                ]
                await ws.send(
                    json.dumps(
                        {
                            "status": "ok",
                            "retcode": 0,
                            "data": {"message_id": 9005},
                            "echo": payload["echo"],
                        }
                    )
                )
                deadline = asyncio.get_running_loop().time() + 2
                while not acked and asyncio.get_running_loop().time() < deadline:
                    await asyncio.sleep(0.02)
            assert acked == [
                (
                    delivery.response.response_id,
                    {
                        "consumer_id": "napcat.qq.main.onebot",
                        "lease_id": delivery.lease_id,
                    },
                )
            ]
        finally:
            server.stop()

    asyncio.run(run_case())


def test_onebot_text_ack_then_tts_rejection_is_publication_uncertain(
    tmp_path,
) -> None:
    async def run_case() -> None:
        acked = []
        nacked = []
        publication_uncertain = []
        errors: list[dict[str, object]] = []
        sent = []
        delivery = _delivery()
        wav = tmp_path / "reply.wav"
        wav.write_bytes(_empty_wav())

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: acked.append(
                (response_id, kwargs)
            ),
            nack_response=lambda response_id, **kwargs: nacked.append(
                (response_id, kwargs)
            ),
            mark_response_publication_started=lambda response_id, **kwargs: None,
            mark_response_publication_uncertain=lambda response_id, **kwargs: (
                publication_uncertain.append((response_id, kwargs))
            ),
            synthesize_text=lambda text, channel, model, voice, fmt: str(wav),
            recorder=SimpleNamespace(
                record_error=lambda **payload: errors.append(payload),
            ),
        )
        server._loop = asyncio.get_running_loop()

        class WebSocket:
            async def send(self, serialized: str) -> None:
                payload = json.loads(serialized)
                sent.append(payload)
                result = (
                    {
                        "status": "ok",
                        "retcode": 0,
                        "data": {"message_id": 9006},
                    }
                    if len(sent) == 1
                    else {
                        "status": "failed",
                        "retcode": 1200,
                        "data": None,
                    }
                )
                server._pending_echo[payload["echo"]].set_result(result)

        await server._deliver_response(WebSocket(), delivery)

        assert [
            [part["type"] for part in payload["params"]["message"]]
            for payload in sent
        ] == [["text"], ["record"]]
        assert acked == []
        assert nacked == []
        assert publication_uncertain == [
            (
                delivery.response.response_id,
                {
                    "consumer_id": "napcat.qq.main.onebot",
                    "lease_id": delivery.lease_id,
                    "error_code": "onebot_retcode_1200",
                },
            )
        ]
        assert errors[-1]["name"] == "onebot.response.publication_uncertain"
        assert errors[-1]["payload"]["reason"] == "partial_action_rejected"
        assert not wav.exists()

    asyncio.run(run_case())


def test_onebot_tts_artifact_is_reused_until_terminal_cleanup(tmp_path) -> None:
    async def run_case() -> None:
        delivery = _delivery()
        wav = tmp_path / "retry-reply.wav"
        wav.write_bytes(_empty_wav())
        calls = 0

        def synthesize(*args) -> str:
            nonlocal calls
            del args
            calls += 1
            return str(wav)

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            synthesize_text=synthesize,
        )
        action = server._connector.bridge.response_to_output_action(delivery.response)
        response_id = delivery.response.response_id

        first = await server._with_speech_output(action, response_id)
        second = await server._with_speech_output(action, response_id)

        assert calls == 1
        assert wav.exists()
        assert first.payload_parts[-1].part_type.value == "voice"
        assert second.payload_parts[-1].part_type.value == "voice"
        server._cleanup_speech_output(response_id)
        assert not wav.exists()

    asyncio.run(run_case())


def test_onebot_speech_uses_llm_core_role_instead_of_connector_route(tmp_path) -> None:
    async def run_case() -> None:
        calls: list[tuple[object, ...]] = []
        wav = tmp_path / "role-tts.wav"
        wav.write_bytes(_empty_wav())

        settings = SimpleNamespace(
            speech=SimpleNamespace(
                stt_enabled=True,
                stt_channel_id=None,
                stt_model_id=None,
                tts_enabled=True,
                tts_channel_id=None,
                tts_model_id=None,
                tts_voice_id=None,
                tts_audio_format="wav",
                tts_dual_output=True,
            )
        )

        def synthesize(*args) -> str:
            calls.append(args)
            return str(wav)

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=SimpleNamespace(load=lambda: settings),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            synthesize_text=synthesize,
        )
        delivery = _delivery()
        action = server._connector.bridge.response_to_output_action(delivery.response)

        output_result = await server._with_speech_output(
            action,
            delivery.response.response_id,
        )

        assert output_result.payload_parts[-1].part_type.value == "voice"
        assert len(calls) == 1
        assert calls[0][1:3] == (None, None)
        server._cleanup_speech_output(delivery.response.response_id)

    asyncio.run(run_case())


def test_onebot_ingress_preserves_slow_voice_before_later_text(tmp_path) -> None:
    async def run_case() -> None:
        submitted: list[int] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        server._submit_event = lambda event: None
        gate = asyncio.Event()

        async def preprocess(websocket, payload):
            del websocket
            if payload["message_id"] == 601:
                await gate.wait()
            return payload

        server._with_speech_transcript = preprocess
        server._connector.information_from_onebot_event = lambda payload: payload
        server._connector.bridge.to_inbound_event = lambda payload: payload
        async def passthrough_interaction(websocket, inbound):
            del websocket
            return inbound

        server._interaction_response_event = passthrough_interaction
        server._submit_event = lambda payload: SimpleNamespace(
            event_id=f"event-{payload['message_id']}",
            run_id="run-voice-order",
            scheduled=True,
            duplicate=False,
            current_status=SimpleNamespace(value="queued"),
            submitted=submitted.append(payload["message_id"]),
        )
        server._ingress_queue = asyncio.Queue(maxsize=4)
        await server._ingress_queue.put((object(), _private_text_event(601, "voice")))
        await server._ingress_queue.put((object(), _private_text_event(602, "text")))
        worker = asyncio.create_task(server._ingress_worker())
        try:
            await asyncio.sleep(0)
            assert submitted == []
            gate.set()
            await asyncio.wait_for(server._ingress_queue.join(), timeout=1)
            assert submitted == [601, 602]
        finally:
            worker.cancel()
            await asyncio.gather(worker, return_exceptions=True)

    asyncio.run(run_case())


def test_onebot_ingress_failure_isolated_and_next_event_continues(tmp_path) -> None:
    async def run_case() -> None:
        submitted: list[int] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )

        def submit(event):
            message_id = int(event["message_id"])
            if message_id == 701:
                raise RuntimeError("poison event")
            submitted.append(message_id)
            return SimpleNamespace(
                event_id=f"event-{message_id}",
                run_id="run-next",
                scheduled=True,
                duplicate=False,
                current_status=SimpleNamespace(value="queued"),
            )

        server._submit_event = submit
        server._connector.information_from_onebot_event = lambda payload: payload
        server._connector.bridge.to_inbound_event = lambda payload: payload
        async def passthrough_interaction(websocket, inbound):
            del websocket
            return inbound

        server._interaction_response_event = passthrough_interaction
        server._ingress_queue = asyncio.Queue(maxsize=4)
        await server._ingress_queue.put((object(), _private_text_event(701, "bad")))
        await server._ingress_queue.put((object(), _private_text_event(702, "good")))
        worker = asyncio.create_task(server._ingress_worker())
        try:
            await asyncio.wait_for(server._ingress_queue.join(), timeout=1)
            assert submitted == [702]
            assert server.health()["accepted_events"] == 1
        finally:
            worker.cancel()
            await asyncio.gather(worker, return_exceptions=True)

    asyncio.run(run_case())


def test_onebot_durable_ingress_retries_then_completes_after_submit(tmp_path) -> None:
    async def run_case() -> None:
        state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
        )
        state.start()
        calls: list[int] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            ingress_repository=state.connector_ingress,
            poll_interval_seconds=0.01,
            lease_seconds=0.2,
        )
        payload = _private_text_event(703, "retry")
        stable_event_id = server._stable_event_id(payload)

        def submit(event):
            message_id = int(event["message_id"])
            calls.append(message_id)
            if len(calls) == 1:
                raise RuntimeError("temporary submit failure")
            return SimpleNamespace(
                event_id=f"event-{message_id}",
                run_id="run-durable-ingress",
                scheduled=True,
                duplicate=False,
                current_status=SimpleNamespace(value="queued"),
            )

        server._submit_event = submit
        server._connector.information_from_onebot_event = lambda value: value
        server._connector.bridge.to_inbound_event = lambda value: value

        async def passthrough_interaction(websocket, inbound):
            del websocket
            return inbound

        server._interaction_response_event = passthrough_interaction
        server._ingress_queue = asyncio.Queue(maxsize=4)
        server._active_ingress_websocket = object()
        worker = asyncio.create_task(server._ingress_worker())
        try:
            await server._handle_message(object(), json.dumps(payload))
            deadline = asyncio.get_running_loop().time() + 3
            record = state.connector_ingress.get_by_stable_event(stable_event_id)
            while (
                record is None
                or record.status != ConnectorIngressStatus.COMPLETED
            ) and asyncio.get_running_loop().time() < deadline:
                await asyncio.sleep(0.02)
                record = state.connector_ingress.get_by_stable_event(stable_event_id)
            assert record is not None
            assert record.status == ConnectorIngressStatus.COMPLETED
            assert record.attempt_count == 2
            assert calls == [703, 703]
        finally:
            worker.cancel()
            await asyncio.gather(worker, return_exceptions=True)
            state.connector_ingress.release_consumer(
                connector_instance_id=server._connector.runtime_instance_id,
                consumer_id=server._consumer_id,
            )
            state.stop()

    asyncio.run(run_case())


def test_onebot_durable_ingress_consumes_invalid_payload_once(tmp_path) -> None:
    async def run_case() -> None:
        state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(tmp_path / "invalid-payload"))
        )
        state.start()
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            ingress_repository=state.connector_ingress,
            poll_interval_seconds=0.01,
        )
        payload = {
            "post_type": "message",
            "message_type": "group",
            "message_id": 705,
            "group_id": 10001,
            "user_id": 20002,
            "self_id": 30003,
            "sender": {"user_id": 20002, "card": "Tester"},
            "message": [{"type": "at", "data": {"qq": ""}}],
        }
        stable_event_id = server._stable_event_id(payload)
        server._submit_event = lambda event: pytest.fail(
            "invalid payload must not reach runtime submission"
        )
        server._ingress_queue = asyncio.Queue(maxsize=4)
        server._active_ingress_websocket = object()
        worker = asyncio.create_task(server._ingress_worker())
        try:
            await server._handle_message(object(), json.dumps(payload))
            deadline = asyncio.get_running_loop().time() + 2
            record = state.connector_ingress.get_by_stable_event(stable_event_id)
            while (
                record is None
                or record.status != ConnectorIngressStatus.COMPLETED
            ) and asyncio.get_running_loop().time() < deadline:
                await asyncio.sleep(0.02)
                record = state.connector_ingress.get_by_stable_event(stable_event_id)
            assert record is not None
            assert record.status == ConnectorIngressStatus.COMPLETED
            assert record.attempt_count == 1
            assert record.last_error is None
        finally:
            worker.cancel()
            await asyncio.gather(worker, return_exceptions=True)
            state.connector_ingress.release_consumer(
                connector_instance_id=server._connector.runtime_instance_id,
                consumer_id=server._consumer_id,
            )
            state.stop()

    asyncio.run(run_case())


def test_onebot_durable_ingress_retries_when_settings_are_temporarily_corrupt(
    tmp_path,
) -> None:
    async def run_case() -> None:
        store = _settings_store(tmp_path, port=_free_port())
        (tmp_path / "napcat_qq_settings.json").write_text(
            "{",
            encoding="utf-8",
        )
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=store,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        server._submit_event = lambda event: pytest.fail(
            "an event must remain pending while connector settings are unreadable"
        )

        accepted = await server._process_event(
            object(),
            _private_text_event(706, "retry after settings repair"),
        )

        assert accepted is False

    asyncio.run(run_case())


def test_onebot_connection_recovers_pending_ingress_after_runtime_restart(
    tmp_path,
) -> None:
    async def run_case() -> None:
        state_root = tmp_path / "runtime-restart"
        settings = _image_settings_store(tmp_path, port=_free_port())
        payload = _private_text_event(704, "recover")
        first_state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(state_root))
        )
        first_state.start()
        probe = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=settings,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
        )
        stable_event_id = probe._stable_event_id(payload)
        first_state.connector_ingress.append(
            stable_event_id=stable_event_id,
            connector_instance_id=probe._connector.runtime_instance_id,
            config_revision=probe._config_revision(),
            raw_payload=payload,
        )
        first_state.stop()

        second_state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(state_root))
        )
        second_state.start()
        submitted = []

        def submit(event):
            submitted.append(event)
            return SubmissionResult(
                event_id=event.event_id,
                run_id=new_run_id(),
                accepted=True,
                scheduled=True,
                current_status=HubRunStatus.QUEUED,
            )

        server = OneBotReverseWebSocketServer(
            connector=_image_connector(),
            settings_store=settings,
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            ingress_repository=second_state.connector_ingress,
            poll_interval_seconds=0.01,
        )
        server.start(submit_event=submit, get_run=lambda run_id: None)
        try:
            port = server.health()["bound_port"]
            async with websockets.connect(f"ws://127.0.0.1:{port}/ws"):
                deadline = asyncio.get_running_loop().time() + 2
                while asyncio.get_running_loop().time() < deadline:
                    receipt = second_state.connector_ingress.get_by_stable_event(stable_event_id)
                    if receipt is not None and receipt.status == ConnectorIngressStatus.COMPLETED:
                        break
                    await asyncio.sleep(0.02)
            record = second_state.connector_ingress.get_by_stable_event(
                stable_event_id
            )
            assert len(submitted) == 1
            assert record is not None
            assert record.status == ConnectorIngressStatus.COMPLETED
        finally:
            server.stop()
            second_state.stop()

    asyncio.run(run_case())


def test_onebot_stuck_submit_times_out_and_later_event_fails_fast(tmp_path) -> None:
    async def run_case() -> None:
        gate = threading.Event()
        calls: list[int] = []
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            submit_timeout_seconds=0.03,
        )

        def submit(payload):
            calls.append(int(payload["message_id"]))
            gate.wait()

        try:
            server._submit_event = submit
            server._connector.information_from_onebot_event = lambda payload: payload
            server._connector.bridge.to_inbound_event = lambda payload: payload
            async def passthrough_interaction(websocket, inbound):
                del websocket
                return inbound

            server._interaction_response_event = passthrough_interaction
            server._ingress_queue = asyncio.Queue(maxsize=4)
            await server._ingress_queue.put((object(), _private_text_event(711, "hang")))
            await server._ingress_queue.put((object(), _private_text_event(712, "next")))
            worker = asyncio.create_task(server._ingress_worker())
            try:
                await asyncio.wait_for(server._ingress_queue.join(), timeout=0.5)
            finally:
                worker.cancel()
                await asyncio.gather(worker, return_exceptions=True)
            assert calls == [711]
            health = server.health()
            assert health["submit_worker"]["worker_limit"] == 1
            assert health["submit_worker"]["abandoned_running"] is True
            assert health["submit_worker"]["timeouts"] == 1
            assert health["submit_worker"]["busy_rejections"] == 1
        finally:
            gate.set()

    asyncio.run(run_case())


def test_onebot_stuck_stt_does_not_block_later_text_event(tmp_path) -> None:
    async def run_case() -> None:
        gate = threading.Event()
        submitted: list[int] = []
        wav = tmp_path / "stuck-voice.wav"
        wav.write_bytes(_empty_wav())
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_speech_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            transcribe_audio=lambda *args: gate.wait(),
            speech_timeout_seconds=0.03,
        )
        try:
            server._submit_event = lambda payload: SimpleNamespace(
                event_id=f"event-{payload['message_id']}",
                run_id="run-after-stt",
                scheduled=True,
                duplicate=False,
                current_status=SimpleNamespace(value="queued"),
                submitted=submitted.append(int(payload["message_id"])),
            )
            server._connector.information_from_onebot_event = lambda payload: payload
            server._connector.bridge.to_inbound_event = lambda payload: payload
            async def passthrough_interaction(websocket, inbound):
                del websocket
                return inbound

            server._interaction_response_event = passthrough_interaction

            class WebSocket:
                async def send(self, serialized: str) -> None:
                    action = json.loads(serialized)
                    server._pending_echo[action["echo"]].set_result(
                        {"status": "ok", "retcode": 0, "data": {"file": str(wav)}}
                    )

            voice = _private_text_event(721, "voice")
            voice["message"] = [{"type": "record", "data": {"file": "voice.amr"}}]
            server._loop = asyncio.get_running_loop()
            server._ingress_queue = asyncio.Queue(maxsize=4)
            await server._ingress_queue.put((WebSocket(), voice))
            await server._ingress_queue.put((WebSocket(), _private_text_event(722, "text")))
            worker = asyncio.create_task(server._ingress_worker())
            try:
                await asyncio.wait_for(server._ingress_queue.join(), timeout=0.5)
            finally:
                worker.cancel()
                await asyncio.gather(worker, return_exceptions=True)
            assert submitted == [721, 722]
            health = server.health()
            assert health["stt_worker"]["worker_limit"] == 1
            assert health["stt_worker"]["abandoned_running"] is True
            assert health["stt_worker"]["timeouts"] == 1
        finally:
            gate.set()

    asyncio.run(run_case())


def test_onebot_ingress_queue_full_backpressures_without_dropping_and_echo_works(
    tmp_path,
) -> None:
    async def run_case() -> None:
        errors: list[dict[str, object]] = []

        class Recorder:
            @staticmethod
            def record_error(**payload) -> None:
                errors.append(payload)

        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(),
            settings_store=_settings_store(tmp_path, port=_free_port()),
            claim_responses=lambda **kwargs: (),
            ack_response=lambda response_id, **kwargs: None,
            nack_response=lambda response_id, **kwargs: None,
            recorder=Recorder(),
            ingress_capacity=1,
        )
        server._ingress_queue = asyncio.Queue(maxsize=1)
        await server._ingress_queue.put((object(), _private_text_event(801, "first")))
        blocked = asyncio.create_task(
            server._handle_message(
                object(), json.dumps(_private_text_event(802, "overflow"))
            )
        )
        await asyncio.sleep(0)
        assert not blocked.done()

        loop = asyncio.get_running_loop()
        echoed = loop.create_future()
        server._pending_echo["echo-1"] = echoed
        await server._handle_message(
            object(), json.dumps({"echo": "echo-1", "status": "ok"})
        )

        assert echoed.result()["status"] == "ok"
        assert server.health()["dropped_events"] == 0

        _, first = await server._ingress_queue.get()
        server._ingress_queue.task_done()
        assert first["message_id"] == 801
        await asyncio.wait_for(blocked, timeout=1)
        _, second = await server._ingress_queue.get()
        server._ingress_queue.task_done()
        assert second["message_id"] == 802
        assert errors == []

    asyncio.run(run_case())


def _private_text_event(message_id: int, text: str) -> dict[str, object]:
    return {
        "post_type": "message",
        "message_type": "private",
        "message_id": message_id,
        "user_id": 20002,
        "self_id": 30003,
        "sender": {"user_id": 20002, "nickname": "Tester"},
        "message": [{"type": "text", "data": {"text": text}}],
    }


def _private_image_event(
    message_id: int,
    image_data: dict[str, object],
) -> dict[str, object]:
    return {
        "post_type": "message",
        "message_type": "private",
        "message_id": message_id,
        "user_id": 20002,
        "self_id": 30003,
        "sender": {"user_id": 20002, "nickname": "Tester"},
        "message": [
            {"type": "text", "data": {"text": "before"}},
            {"type": "image", "data": image_data},
            {"type": "text", "data": {"text": "after"}},
        ],
    }


def _empty_wav() -> bytes:
    return bytes.fromhex(
        "524946462400000057415645666d74201000000001000100803e0000007d0000"
        "020010006461746100000000"
    )


def test_onebot_record_path_must_stay_under_the_configured_cache_root(
    tmp_path,
) -> None:
    allowed = tmp_path / "napcat-cache"
    outside = tmp_path / "outside"
    allowed.mkdir()
    outside.mkdir()
    safe_wav = allowed / "safe.wav"
    unsafe_wav = outside / "unsafe.wav"
    safe_wav.write_bytes(_empty_wav())
    unsafe_wav.write_bytes(_empty_wav())

    assert (
        OneBotReverseWebSocketServer._validated_record_path(
            str(safe_wav),
            [str(allowed)],
        )
        == safe_wav.resolve()
    )
    with pytest.raises(ValueError, match="outside allowed roots"):
        OneBotReverseWebSocketServer._validated_record_path(
            str(unsafe_wav),
            [str(allowed)],
        )


def _delivery() -> ResponseDelivery:
    response = HubResponse(
        response_id=new_response_id(),
        run_id=new_run_id(),
        inbound_event_id=new_event_id(),
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=ReplyTarget(
            adapter="napcat.qq.main",
            instance_id="napcat-main",
            address={"scope": "direct", "user_id": "20002"},
        ),
        items=[ResponseTextItem(text="hello qq")],
    )
    return ResponseDelivery(
        response=response,
        emission_key="final:test",
        status=ResponseDeliveryStatus.LEASED,
        attempt_count=1,
        consumer_id="napcat.qq.main.onebot",
        lease_id="lease_test",
        lease_expires_at=utc_now() + timedelta(seconds=30),
    )
