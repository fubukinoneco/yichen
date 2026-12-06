from __future__ import annotations

import asyncio
import base64
import json
import socket
import threading

import pytest
import websockets
from websockets.exceptions import ConnectionClosedError

from core.beichen_hub.connectors import NapCatQQConnector, NapCatSettingsStore
from core.beichen_hub.connectors import onebot_server as module
from core.beichen_hub.contracts import HubRunStatus, SubmissionResult, new_run_id


def _server(tmp_path):
    store = NapCatSettingsStore(tmp_path / "settings.json", route_provider=lambda: [])
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    store.update({"reverse_websocket": {"host": "127.0.0.1", "port": port, "path": "/ws", "token": None}})
    return module.OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(), settings_store=store,
        claim_responses=lambda **kwargs: (),
        ack_response=lambda *args, **kwargs: None,
        nack_response=lambda *args, **kwargs: None,
        poll_interval_seconds=0.05,
    )


def test_frame_budget_covers_supported_base64_file_without_unbounded_queue():
    encoded_file = 4 * ((module._MAX_ONEBOT_INLINE_BYTES + 2) // 3)
    assert encoded_file + 1024 <= module._MAX_ONEBOT_MESSAGE_BYTES <= encoded_file + 65536
    assert 1 <= module._ONEBOT_MAX_QUEUED_FRAMES <= 2
    assert module._MAX_ONEBOT_EVENT_BYTES < module._MAX_ONEBOT_INLINE_BYTES
    assert module._MAX_ONEBOT_MESSAGE_BYTES < 100 * 1024 * 1024


def test_large_action_receipt_does_not_disconnect_following_text(tmp_path):
    server = _server(tmp_path)
    accepted = threading.Event()
    events = []

    def submit(event):
        events.append(event)
        accepted.set()
        return SubmissionResult(event_id=event.event_id, run_id=new_run_id(),
                                accepted=True, scheduled=True, current_status=HubRunStatus.QUEUED)

    server.start(submit_event=submit, get_run=lambda run_id: None)

    async def run():
        async with websockets.connect(f"ws://127.0.0.1:{server.health()['bound_port']}/ws") as peer:
            # A late/unknown action receipt must also obey the same transport bound.
            receipt = json.dumps({"echo": "late-test-action", "status": "ok", "retcode": 0,
                                  "data": {"base64": base64.b64encode(b"x" * (900 * 1024)).decode("ascii")}})
            assert len(receipt) > 1024 * 1024
            await peer.send(receipt)
            await peer.send(json.dumps({
                "post_type": "message", "message_type": "private", "message_id": 122,
                "message": "x" * (module._MAX_ONEBOT_EVENT_BYTES + 1),
            }))
            await peer.send(json.dumps({
                "post_type": "message", "message_type": "private", "message_id": 123,
                "user_id": 20002, "self_id": 30003, "sender": {"user_id": 20002},
                "message": [{"type": "text", "data": {"text": "after large receipt"}}],
            }))
            assert await asyncio.to_thread(accepted.wait, 3)
            await asyncio.wait_for(await peer.ping(), 2)

    try:
        asyncio.run(run())
        assert len(events) == 1
    finally:
        server.stop()


def test_oversized_message_is_still_rejected(tmp_path, monkeypatch):
    monkeypatch.setattr(module, "_MAX_ONEBOT_MESSAGE_BYTES", 1024)
    server = _server(tmp_path)
    server.start(submit_event=lambda event: None, get_run=lambda run_id: None)

    async def run():
        async with websockets.connect(f"ws://127.0.0.1:{server.health()['bound_port']}/ws") as peer:
            await peer.send("x" * 2048)
            with pytest.raises(ConnectionClosedError) as error:
                await asyncio.wait_for(peer.recv(), 3)
            assert error.value.rcvd.code == 1009

    try:
        asyncio.run(run())
    finally:
        server.stop()
