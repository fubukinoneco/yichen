from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from shutil import copytree
from threading import Event, Thread
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest
from pydantic import ValidationError

from core.conversation_framework import ConversationFramework, FrameworkActor
from core.conversation_framework.native_host import ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_INVOKE, NativeConversationHost
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.agent_runtime.contracts import QUEUE_RECEIPT, QueueStart, TurnRequest
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


def _id():
    return uuid4().hex


def _turn(item):
    return {key: item[key] for key in ("turn_id", "turn_epoch")}


def _watch(private, turn, states):
    cursor, events = 0, []
    deadline = monotonic() + 20
    while monotonic() < deadline:
        page = private("events.read", after_sequence=cursor, wait_ms=1000, limit=100)
        events.extend(page["events"])
        cursor = page["next_sequence"]
        for event in page["events"]:
            payload = event["payload"]
            if event["kind"] == "turn.state" and _turn(payload) == _turn(turn):
                if payload["state"] in states:
                    return events
                assert payload["state"] not in {"completed", "failed", "interrupted", "unknown"}, payload
    pytest.fail(f"No expected terminal event after sequence {cursor}")


@pytest.fixture
def live(tmp_path, monkeypatch):
    initial = "initial model request A"
    started, release = Event(), Event()
    seen = []
    attachment_path = tmp_path / "queue-copy.txt"
    attachment_path.write_text("this local attachment must not ride the promotion", encoding="utf-8")

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append(wire)
            if len(seen) == 1:
                assert wire["messages"][-1]["content"] == initial
                started.set()
                assert release.wait(10)
            body = json.dumps({"choices": [{"message": {"content": "loopback reply"}, "finish_reason": "stop"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def gateway(*, parent_request_id, operation, payload, **kwargs):
        if (parent_request_id, operation) == (ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK):
            assert payload["action"] == "attachment.select"
            return {"paths": [str(attachment_path)]}
        return {"state": "unavailable"}

    monkeypatch.setattr(runtime._host_gateway, "request", gateway)

    def call(operation, payload, *, failure=None):
        reply = _call(runtime, operation, payload)
        assert reply.failure == (None if failure is None else (failure, False)), reply.failure
        return reply.completed

    def native(operation, /, failure=None, **payload):
        return call(NATIVE_INVOKE, {"owner_person_id": "local-person", "subject_id": "queue-promotion-owner",
            "workspace_id": "local-workspace", "identity_epoch": "isolated-fixture", "operation": operation,
            "payload": payload}, failure=failure)

    def private(operation, /, failure=None, **payload):
        return native("llm.interactive." + operation, **scope, failure=failure, **payload)

    def watch(turn, *states):
        return _watch(private, turn, states)

    try:
        runtime.start()
        for channel_id in ("backup_chat", "other_chat"):
            snapshot = call("llm.management.providers.snapshot", {"schema_version": "2.0",
                "operation": "llm.management.providers.snapshot"})
            setup = _put_provider_payload(key=f"queue-promotion-{channel_id}")
            setup["expected_revision"] = snapshot["catalog_revision"]
            setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                     credential_value="queue-promotion-loopback-key")
            setup["mutation"]["channel"].update(channel_id=channel_id, adapter="openai",
                base_url=f"http://127.0.0.1:{server.server_port}/v1", auth_kind="bearer",
                options={"api_variant": "openai_chat_completions"})
            apply_fixture_channel(runtime, setup)
        controls = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        applied = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": controls["settings"]["settings_revision"],
            "caller_idempotency_key": "queue-promotion-default",
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})
        assert applied["disposition"] == "applied"
        session = native("conversation.framework.session.create", mutation_id=_id(), project_id=None,
                         title="Queue promotion test")["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        turn = private("turn.start", request_id=_id(), text=initial)
        assert started.wait(10), private("events.read", limit=100)
        yield SimpleNamespace(private=private, native=native, scope=scope, session=session,
                              turn=turn, release=release, seen=seen, watch=watch)
    finally:
        release.set()
        try:
            runtime.stop()
        finally:
            server.shutdown()
            server.server_close()
            worker.join(5)


def _command(turn, queued):
    return {"request_id": _id(), "entry_id": queued["entry_id"], "expected_revision": queued["revision"],
            **{f"expected_{key}": value for key, value in _turn(turn).items()}}


def test_active_queue_start_requires_exact_pair_and_entry():
    body = {"project_id": _id(), "conversation_id": _id(), "request_id": _id(), "expected_revision": 1}
    assert QueueStart.model_validate(body).expected_turn_id is None
    for fields in ({"expected_turn_id": _id()}, {"expected_turn_epoch": _id(), "entry_id": _id()},
                   {"expected_turn_id": _id(), "expected_turn_epoch": _id()},
                   {"expected_turn_id": None, "expected_turn_epoch": None}):
        with pytest.raises(ValidationError):
            QueueStart.model_validate({**body, **fields})


def test_queue_entry_is_promoted_once_at_next_model_boundary(live):
    call = live.private
    attachment = live.native("conversation.framework.attachment.select", **live.scope, request_id=_id(), limit=1)
    saved = live.native("conversation.framework.attachment.add", **live.scope, request_id=_id(),
                        selection_ref=attachment["items"][0]["selection_ref"])["attachment"]["id"]
    alternate = call("turn.queue", request_id=_id(), text="never send this to the first route",
                     model_option_ref=provider_model_option_ref("other_chat", "backup_model"))
    command = _command(live.turn, alternate)
    before = call("queue.list")
    call("queue.start", **command, failure="llm.interactive.queue_steer_incompatible")
    assert call("queue.list") == before and len(live.seen) == 1
    call("queue.remove", request_id=_id(), expected_revision=alternate["revision"], entry_id=alternate["entry_id"])

    body = "User text beyond queue preview: " + "\u5f53\u524d\u8f6e " * 120
    queued = call("turn.queue", request_id=_id(), text=body, attachment_ids=[saved])
    command = _command(live.turn, queued)
    before = call("queue.list")
    call("queue.start", **command, failure="llm.interactive.queue_steer_has_attachments")
    call("queue.start", **{**command, "expected_turn_epoch": _id()}, failure="llm.interactive.turn_stale")
    call("queue.start", **{**command, "expected_revision": queued["revision"] - 1}, failure="llm.interactive.queue_conflict")
    call("queue.start", request_id=_id(), entry_id=queued["entry_id"], expected_revision=queued["revision"],
         failure="llm.interactive.turn_busy")
    assert call("queue.list") == before and len(live.seen) == 1

    updated = call("queue.update", request_id=_id(), entry_id=queued["entry_id"], expected_revision=queued["revision"],
                   text=body, attachment_ids=[])
    command = _command(live.turn, {**queued, "revision": updated["revision"]})
    receipt = call("queue.start", **command)
    assert receipt == call("queue.start", **command)
    assert receipt["action"] == "queue.start" and receipt["disposition"] == "queued"
    assert _turn(receipt) == _turn(live.turn) and receipt["entry_id"] == queued["entry_id"]
    assert call("queue.list")["entries"] == []
    request_id = receipt["request_id"]
    assert call("queue.receipt", request_id=request_id)["receipt"] == {
        **receipt, "promotion": {"text": body, "status": "pending"}}
    live.release.set()
    events = live.watch(live.turn, "completed")
    accepted, = (event["payload"] for event in events if event["kind"] == "queue.state" and "promotion" in event["payload"])
    assert "activated" not in accepted and "_promotion" not in accepted
    assert accepted["promotion"] == {**_turn(live.turn), "request_id": request_id, "entry_id": queued["entry_id"],
                                      "text": body, "status": "pending"}
    user_item, = (event["payload"] for event in events if event["kind"] == "item.completed"
                  and event["payload"]["item_id"] == request_id)
    assert _turn(user_item) == _turn(live.turn) and user_item["text"] == body and user_item["complete"]
    assert {_turn(event["payload"])["turn_id"] for event in events if event["kind"] == "turn.state"} == {live.turn["turn_id"]}
    assert len(live.seen) == 2
    assert not any(message["content"] == body for message in live.seen[0]["messages"])
    promoted, = (message for message in live.seen[1]["messages"] if message["content"] == body)
    assert promoted == {"content": body, "role": "user"}
    assert call("queue.receipt", request_id=request_id)["receipt"] == {**receipt, "promotion": {"text": body, "status": "included"}}


@pytest.mark.parametrize("lose_receipt", [False, True])
def test_unconsumed_promotion_is_not_replayed_on_interrupt(live, monkeypatch, lose_receipt):
    call = live.private
    body = "card body remains visible when not sent"
    queued = call("turn.queue", request_id=_id(), text=body)
    command = _command(live.turn, queued)
    if lose_receipt:
        original = NativeConversationHost._runtime_event

        def lose_after_commit(self, context, event_id, kind, payload, **kwargs):
            result = original(self, context, event_id, kind, payload, **kwargs)
            if payload.get("_receipt", {}).get("request_id") == command["request_id"]:
                raise OSError("simulated loss after durable write")
            return result

        monkeypatch.setattr(NativeConversationHost, "_runtime_event", lose_after_commit)
        call("queue.start", **command, failure="llm.interactive.result_unknown")
    else:
        assert call("queue.start", **command)["disposition"] == "queued"
    request_id = command["request_id"]
    assert call("queue.receipt", request_id=request_id)["receipt"]["promotion"] == {"text": body, "status": "pending"}
    call("turn.interrupt", request_id=_id(), **{f"expected_{key}": value for key, value in _turn(live.turn).items()})
    live.release.set()
    events = live.watch(live.turn, "interrupted", "unknown")
    assert len([event for event in events if event["kind"] == "queue.state" and "promotion" in event["payload"]]) == 1
    assert not any(event["kind"] == "item.completed" and event["payload"].get("item_id") == request_id for event in events)
    assert call("queue.list")["entries"] == [] and len(live.seen) == 1
    assert call("queue.receipt", request_id=request_id)["receipt"]["promotion"] == {"text": body, "status": "not_included"}


def test_permission_change_rejects_promotion_and_keeps_original_entry(live):
    call = live.private
    queued = call("turn.queue", request_id=_id(), text="keep this original entry")
    before = call("queue.list")
    live.native("conversation.framework.session.policy.update", **live.scope, mutation_id=_id(),
                expected_revision=live.session["revision"], expected_owner_epoch=live.session["owner_epoch"],
                permission_mode="auto_review" if live.session["permission_mode"] != "auto_review" else "user_approval")
    command = _command(live.turn, queued)
    call("queue.start", **command, failure="llm.interactive.queue_steer_policy_changed")
    assert call("queue.list") == before and len(live.seen) == 1
    assert call("queue.receipt", request_id=command["request_id"])["receipt"] is None


def test_legacy_queue_start_starts_a_paused_row_when_idle_and_keeps_digest(live):
    call = live.private
    queued = call("turn.queue", request_id=_id(), text="still starts independently when idle")
    call("turn.interrupt", request_id=_id(), **{f"expected_{key}": value for key, value in _turn(live.turn).items()})
    live.release.set()
    live.watch(live.turn, "interrupted")
    queue = call("queue.list")
    assert queue["paused"] and [entry["entry_id"] for entry in queue["entries"]] == [queued["entry_id"]]
    payload = {"request_id": _id(), "expected_revision": queue["revision"], "entry_id": queued["entry_id"]}
    accepted = call("queue.start", **payload)
    assert accepted["disposition"] == "accepted" and _turn(accepted) == _turn(queued) != _turn(live.turn)
    assert accepted["request_sha256"] == canonical_sha256({"action": "queue.start", "request": {**live.scope, **payload}})
    assert call("queue.start", **payload) == accepted
    assert call("queue.receipt", request_id=payload["request_id"])["receipt"] == accepted
    live.watch(accepted, "completed")
    assert len(live.seen) == 2


def test_full_pending_steer_slots_leave_the_next_row_in_queue(live):
    call = live.private
    for index in range(8):
        queued = call("turn.queue", request_id=_id(), text=f"pending exact command {index}")
        assert call("queue.start", **_command(live.turn, queued))["disposition"] == "queued"
    extra = call("turn.queue", request_id=_id(), text="the extra row remains queued")
    before = call("queue.list")
    command = _command(live.turn, extra)
    call("queue.start", **command, failure="llm.interactive.queue_full")
    assert call("queue.list") == before and len(live.seen) == 1
    assert call("queue.receipt", request_id=command["request_id"])["receipt"] is None
    call("turn.interrupt", request_id=_id(), **{f"expected_{key}": value for key, value in _turn(live.turn).items()})
    live.release.set()
    live.watch(live.turn, "interrupted", "unknown")
    assert call("queue.list")["entries"] == before["entries"]


def test_queue_promotion_waits_for_the_live_furnace_checkpoint(tmp_path, monkeypatch):
    from core.llm_core.channel_registry import channel_safety_projection
    from core.llm_core.contracts import Operation
    from core.llm_core.search_channels import BeichenSearchChannels
    from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
    from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
    from tests.beichen_hub.test_furnace_private import _mock_openai_wire, _row, _setup
    from tests.beichen_hub.test_furnace_workbench_consumer import _Relay

    a_started, a_release, b_check, b_release = Event(), Event(), Event(), Event()
    bodies = []

    def upstream(request):
        bodies.append(json.loads(request.content))
        if len(bodies) == 1:
            a_started.set()
            assert a_release.wait(12)
        return httpx.Response(200, json={"choices": [{"message": {"content": "owner-backed reply"}, "finish_reason": "stop"}]})

    _mock_openai_wire(monkeypatch, upstream)
    channel = _row("openai", model="fixture-main", operations={Operation.CHAT}).model_copy(update={"channel_role": "chat"})
    owner, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    relay = _Relay(owner, checkpoint)
    host = SidecarHostGateway()

    def host_request(**kwargs):
        return relay.request(**kwargs) if kwargs["parent_request_id"] == "workbench-native-furnace" else {"state": "unavailable"}

    monkeypatch.setattr(host, "request", host_request)
    project, resources = Path(__file__).resolve().parents[3], tmp_path / "resources"
    for relative in ("core/yichen_llm_workbench/config", "tool_packages/browser.service", "tool_packages/beichen.target",
                     "tool_packages/resource_index.structure"):
        copytree(project / relative, resources / relative)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root), search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host)
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})

    def check(*, payload, **_):
        submits = [fact["attempt_id"] for kind, fact in relay.requests if kind == "submit"]
        if len(submits) == 2 and payload["attempt_id"] == submits[1]:
            b_check.set()
            assert b_release.wait(12)
        return runtime.check_furnace_effect(payload)

    monkeypatch.setattr(checkpoint, "request", check)

    def call(operation, /, **payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, result.failure
        return result.completed

    def native(operation, /, **payload):
        return call(NATIVE_INVOKE, owner_person_id="person-id", subject_id="promotion-furnace-owner", workspace_id="fixture-workspace",
                    identity_epoch="fixture-session", operation=operation, payload=payload)

    def private(operation, /, **payload):
        return native("llm.interactive." + operation, **scope, **payload)

    try:
        runtime.start()
        controls = call("llm.control.snapshot", operation="llm.control.snapshot", schema_version="2.0")
        assert call("llm.control.apply", operation="llm.control.apply", schema_version="2.0",
                    expected_settings_revision=controls["settings"]["settings_revision"], caller_idempotency_key="queue-furnace-default",
                    patch={"default_main_model_ref": provider_model_option_ref("openai", "fixture-main")})["disposition"] == "applied"
        row = native("conversation.framework.session.create", mutation_id=_id(), project_id=None, title="Furnace fixture")["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        first = private("turn.start", request_id=_id(), text="Furnace A")
        assert a_started.wait(10), private("events.read", limit=100)
        text = "same owner and exact next Furnace sample"
        queued = private("turn.queue", request_id=_id(), text=text)
        receipt = private("queue.start", **_command(first, queued))
        a_release.set()
        assert b_check.wait(10), private("events.read", limit=100)
        request_id = receipt["request_id"]
        assert len(bodies) == 1 and private("queue.receipt", request_id=request_id)["receipt"]["promotion"]["status"] == "pending"
        b_release.set()
        events = _watch(private, first, ("completed",))
        item, = (event["payload"] for event in events if event["kind"] == "item.completed"
                 and event["payload"]["item_id"] == request_id)
        assert _turn(item) == _turn(first) and item["text"] == text and item["complete"]
        assert len(bodies) == 2 and [sum(message["content"] == text for message in body["messages"]) for body in bodies] == [0, 1]
        assert private("queue.receipt", request_id=request_id)["receipt"]["promotion"]["status"] == "included"
    finally:
        a_release.set()
        b_release.set()
        try:
            runtime.stop()
        finally:
            owner.close()
            gateway.stop()


def test_promotion_reopen_keeps_unconsumed_body_out_of_model_history(tmp_path):
    direct = FrameworkActor("queue-owner", "workspace", core_admin=True)
    actor = [direct]

    def open_owner():
        return ConversationFramework(tmp_path, resolve_actor=lambda: actor[0], model_options=lambda: ("primary",))

    owner = open_owner()
    try:
        session = owner.dispatch("conversation.framework.session.create", {"mutation_id": _id(), "project_id": None,
                                 "title": "Recovery fixture"})["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        target = owner.issue_binding(**scope)
        turn = {"turn_id": _id(), "turn_epoch": _id()}
        target.append_event(_id(), "turn.command", {**turn, "request_id": _id(), "request_sha256": "a" * 64,
                            "action": "start", "disposition": "accepted"})
        target.transition(turn["turn_id"], "queued")
        body = "original body remains available after restart"
        record = {"entry_id": _id(), "turn_id": _id(), "turn_epoch": turn["turn_epoch"], "text": body,
                  "model_option_ref": None, "attachment_ids": [], "_owner": {"subject_id": target.subject_id,
                      "owner_epoch": target.owner_epoch, "revision": target.authority_revision}}
        target.append_event(_id(), "queue.state", queue_event(target.read_queue(), [record], paused=False, record=record))
        request = TurnRequest(**scope, request_id=_id())
        receipt = {**turn, "request_id": request.request_id, "request_sha256": "b" * 64, "revision": 2,
                   "entry_id": record["entry_id"], "action": "queue.start", "disposition": "queued"}
        sender = owner.issue_binding(**scope)
        promotion = queue_event(sender.read_queue(), [], paused=False, receipt=receipt,
                                receipt_subject=sender.subject_id, promotion=record)
        assert sender._queue_promotion(target, target, **turn, model_ref="primary", write=(_id(), promotion)) > 0
        assert owner.read_operation_receipt(QUEUE_RECEIPT, request)["promotion"]["status"] == "pending"
    finally:
        owner.close()

    owner = open_owner()
    try:
        page = owner.read_events(**scope)
        assert page["queue"]["entries"] == []
        assert any(event["kind"] == "turn.state" and event["payload"] == {**turn, "state": "interrupted",
                   "code": "conversation.framework.reopened_without_execution"} for event in page["events"])
        assert owner.read_operation_receipt(QUEUE_RECEIPT, request) == {**receipt, "promotion": {
            "text": body, "status": "not_included"}}
        assert body not in repr(owner.issue_binding(**scope).read_context(4096))
        actor[0] = FrameworkActor("another-admin", "workspace", core_admin=True)
        assert owner.read_operation_receipt(QUEUE_RECEIPT, request) is None
        assert not any("promotion" in event["payload"] for event in owner.read_events(**scope)["events"])
    finally:
        owner.close()
