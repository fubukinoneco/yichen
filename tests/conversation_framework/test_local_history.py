"""Bounded historical readback through the direct native conversation and model wire."""

from dataclasses import replace
import json
from pathlib import Path
from shutil import copytree
from time import monotonic
from traceback import format_exc
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.beichen_control import History, Target, workbench_history
from core.conversation_framework.local_history import RETAINED_RESULT, local_history_ref, redact_archived_foreign_reads
from core.conversation_framework.native_host import ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_INVOKE
from core.conversation_framework.workbench_conversation_control import ACTION_REFS, SELECT_REF
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.context import RolloutEntry, RolloutRef, RolloutSnapshot, exchange_projection
from core.yichen_llm_workbench.v2.agent_runtime.provider_items import PRIVATE_EXCHANGE, PRIVATE_ITEM_ID
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.beichen_hub.test_furnace_private import _mock_openai_wire, _row, _setup
from tests.beichen_hub.test_furnace_workbench_consumer import _Relay
from tests.conversation_framework.test_attachment_delivery import _attempt, _commit_proof, _final
from tests.conversation_framework.test_user_image_attachment_furnace import image_bytes, image_fact, wire_images
from tests.yichen_llm_workbench.test_conversation_engineering import native
from tests.yichen_llm_workbench.test_conversation_framework import start
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_TOOL = tool_function_name(local_history_ref())
_OTHER_TOOLS = {tool_function_name(ref) for ref in (*ACTION_REFS, SELECT_REF)}
_CHANNEL = "history-fixture"
_MODEL = provider_model_option_ref(_CHANNEL, "m")
_ATTACH = "conversation.framework.attachment."
_EARLIER = "Prior user text available on continuous dialogue."
_ANSWER = "Fixture turn completed."
_ASK = "Go back to the old blue picture and inspect that one."
_FOLLOW = "Continue normally without rereading an attachment."
_DOC = b"Text body from an explicitly selected historical file."


def _answer():
    return httpx.Response(200, json={"choices": [{"message": {"content": _ANSWER}, "finish_reason": "stop"}]})


def _read(wire, arguments):
    names = {tool["function"]["name"] for tool in wire.get("tools", ())}
    assert _TOOL in names and not names & _OTHER_TOOLS
    call = {"id": "history-" + uuid4().hex, "type": "function", "function": {
        "name": _TOOL, "arguments": json.dumps(arguments)}}
    return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [call]},
                                                  "finish_reason": "tool_calls"}]})


def _result(message):
    assert message["role"] == "tool"
    result = json.loads(message["content"])
    assert result["executed"] is True and result["effect"] is False, result
    return result["result"]


@pytest.fixture
def conversation(tmp_path, monkeypatch, request):
    pending, wires, scripts, provider_errors = [], [], [], []

    def provider(http_request):
        assert http_request.url.host == f"{_CHANNEL}.invalid"
        wire = json.loads(http_request.content)
        wires.append(wire)
        try:
            return scripts.pop(0)(wire)
        except Exception:
            provider_errors.append(format_exc())
            raise

    channel = _row(_CHANNEL, endpoint=f"https://{_CHANNEL}.invalid/v1", operations={Operation.CHAT})
    channel.models[0].capabilities = set(getattr(request, "param", ("tool_calling",)))
    _mock_openai_wire(monkeypatch, provider)
    owner, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, (channel,), stub=False)
    request.addfinalizer(gateway.stop)
    request.addfinalizer(owner.close)
    relay = _Relay(owner, checkpoint)
    host = SidecarHostGateway()
    original = host.request
    identity = dict(owner_person_id="person-id", subject_id="local-user", workspace_id="history-workspace", identity_epoch="1")

    def host_request(*, operation, parent_request_id, payload, timeout_seconds):
        if operation.startswith("host.furnace."):
            return relay.request(operation=operation, parent_request_id=parent_request_id, payload=payload,
                                 timeout_seconds=timeout_seconds)
        if operation == NATIVE_CALLBACK and payload.get("action") == "attachment.select":
            scope, path = pending.pop(0)
            assert parent_request_id == ATTACHMENT_PICKER_ROUTE and payload == {
                **identity, "action": "attachment.select", "payload": {**scope, "limit": 1}}
            return {"paths": [str(path)]}
        # The fixture installs no Sequence capability gateway.
        return original(operation=operation, parent_request_id=parent_request_id, payload=payload,
                        timeout_seconds=timeout_seconds)

    monkeypatch.setattr(host, "request", host_request)
    repo, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(repo / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"), channel_permit_root=str(tmp_path / "channel-permits"))
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})
    runtime.start()
    request.addfinalizer(runtime.stop)
    monkeypatch.setattr(checkpoint, "request", lambda *, payload, **_: runtime.check_furnace_effect(payload))

    def dispatch(operation, payload):
        reply = _call(runtime, operation, payload)
        assert reply.failure is None, (operation, reply.failure, relay.errors)
        return reply.completed

    def native(operation, **payload):
        return dispatch(NATIVE_INVOKE, {**identity, "operation": operation, "payload": payload})

    def session(title, *, mode="user_approval", project=None):
        row = native("conversation.framework.session.create", project_id=project, mutation_id=uuid4().hex,
                     title=title, permission_mode=mode)["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        return scope, {**scope, "owner_epoch": row["owner_epoch"]}

    def add(scope, name, data):
        path = tmp_path / name
        path.write_bytes(data)
        pending.append((scope, path))
        selection = native(_ATTACH + "select", **scope, request_id=uuid4().hex, limit=1)
        [item] = selection["items"]
        return native(_ATTACH + "add", **scope, request_id=uuid4().hex,
                      selection_ref=item["selection_ref"])["attachment"]["id"]

    def start(scope, text, attachments=()):
        return native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text=text,
                      model_option_ref=_MODEL, attachment_ids=list(attachments))["turn_id"]

    def events(scope, turn_id, kind, *, cursor=0, timeout_seconds=35):
        gathered = []
        deadline = monotonic() + timeout_seconds
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", **scope, after_sequence=cursor, wait_ms=500)
            cursor = page["next_sequence"]
            relevant = [row for row in page["events"] if row["payload"].get("turn_id") == turn_id]
            gathered.extend(relevant)
            result = next((row["payload"] for row in gathered if row["kind"] == kind and (kind != "turn.state" or
                row["payload"].get("state") in {"completed", "failed", "unknown", "interrupted"})), None)
            if result is not None:
                assert not provider_errors, provider_errors
                return result, gathered
        pytest.fail(f"Unsettled fixture; events={gathered[-12:]} relay={relay.errors}; provider={provider_errors}")

    settings = dispatch("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
    assert dispatch("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
        "expected_settings_revision": settings["settings"]["settings_revision"], "caller_idempotency_key": "history-fixture",
        "patch": {"default_main_model_ref": _MODEL}})["disposition"] == "applied"
    yield SimpleNamespace(runtime=runtime, native=native, session=session, add=add, start=start, events=events,
                          scripts=scripts, wires=wires, relay=relay)


def test_continuous_history_discovers_and_sends_only_one_historical_image(conversation):
    c = conversation
    scope, _ = c.session("Normal private dialogue")
    blue, red = image_bytes("PNG", "blue"), image_bytes("PNG", "red")
    items = [c.add(scope, name, value) for name, value in (("old-blue.png", blue), ("old-red.png", red), ("note.txt", _DOC))]
    c.scripts.append(lambda _: _answer())
    initial = c.start(scope, _EARLIER, items)
    assert c.events(scope, initial, "turn.state")[0]["state"] == "completed"
    assert wire_images(c.wires[0]) == [image_fact("image/png", image) for image in (blue, red)]
    locators = {}

    def ask(wire):
        texts = [msg["content"] for msg in wire["messages"] if msg["role"] == "user"]
        assert any(_EARLIER in text for text in texts) and texts[-1] == _ASK and not wire_images(wire)
        return _read(wire, {"action": "history"})

    def index(wire):
        result = _result(wire["messages"][-1])
        assert not wire_images(wire)
        previous = next(row for row in result["messages"] if row["text"] == _EARLIER)
        assert {a["filename"] for a in previous["attachments"]} == {"old-blue.png", "old-red.png", "note.txt"}
        for a in previous["attachments"]:
            locators[a["filename"]] = {"sequence": previous["sequence"], "attachment_id": a["attachment_id"]}
        assert all("path" not in a for a in previous["attachments"])
        return _read(wire, {"action": "attachment", **locators["old-blue.png"]})

    def image(wire):
        assert wire_images(wire) == [image_fact("image/png", blue)]
        assert _result(wire["messages"][-2])["filename"] == "old-blue.png"
        return _read(wire, {"action": "attachment", **locators["note.txt"]})

    def document(wire):
        assert not wire_images(wire)
        assert _result(wire["messages"][-1])["content"] == _DOC.decode()
        return _answer()

    c.scripts.extend([ask, index, image, document])
    turn = c.start(scope, _ASK)
    terminal, events = c.events(scope, turn, "turn.state")
    assert terminal["state"] == "completed", (terminal, events[-5:])
    assert not any(event["kind"] == "approval.requested" for event in events)
    assert _DOC.decode() not in json.dumps(events)
    c.scripts.append(lambda _: _answer())
    later = c.start(scope, _FOLLOW)
    assert c.events(scope, later, "turn.state")[0]["state"] == "completed"
    assert not wire_images(c.wires[-1]) and _DOC.decode() not in json.dumps(c.wires[-1])
    uploads = [body for action, body in c.relay.requests if action == "asset" and body["direction"] == "upload"]
    assert len(uploads) == 3
    assert uploads[0]["attempt_id"] == uploads[1]["attempt_id"] != uploads[2]["attempt_id"]
    blue_sha, red_sha = (image_fact("image/png", data)["sha256"] for data in (blue, red))
    # Staging sorts opaque asset IDs; model-message order is asserted above.
    assert sorted(row["header"]["sha256"] for row in uploads[:2]) == sorted([blue_sha, red_sha])
    assert uploads[2]["header"]["sha256"] == blue_sha
    assert not c.scripts


def test_full_does_not_bypass_target_identity_and_revoked_attachment_never_reaches_provider(conversation, monkeypatch):
    from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime

    c = conversation
    target, exact = c.session("Other local conversation")
    source, _ = c.session("Reader", mode="full")
    blue = image_bytes("PNG", "blue")
    attachment_id = c.add(target, "private.png", blue)
    c.scripts.append(lambda _: _answer())
    seeded = c.start(target, _EARLIER, [attachment_id])
    assert c.events(target, seeded, "turn.state")[0]["state"] == "completed"
    revoked = []
    record = InteractiveAgentRuntime._record_effect

    def revoke_at_checkpoint(self, turn, kind, payload, **kw):
        if kind == "model_check" and turn.provider_history_current is not None and len(c.wires) == 4 and not revoked:
            revoked.append(c.native(_ATTACH + "remove", **target, request_id=uuid4().hex, attachment_id=attachment_id))
        return record(self, turn, kind, payload, **kw)

    monkeypatch.setattr(InteractiveAgentRuntime, "_record_effect", revoke_at_checkpoint)

    def wrong_then_exact(wire):
        assert not wire_images(wire) and _EARLIER not in json.dumps(wire)
        result = json.loads(wire["messages"][-1]["content"])
        assert result["executed"] is False
        return _read(wire, {"action": "history", "target": exact})

    def select(wire):
        assert not wire_images(wire)
        [message] = [row for row in _result(wire["messages"][-1])["messages"] if row["text"] == _EARLIER]
        [attachment] = message["attachments"]
        return _read(wire, {"action": "attachment", "target": exact, "sequence": message["sequence"],
                            "attachment_id": attachment["attachment_id"]})

    c.scripts.extend([lambda wire: _read(wire, {"action": "history", "target": {**exact, "owner_epoch": exact["owner_epoch"] + 1}}),
                      wrong_then_exact, select])
    reader = c.start(source, "Read one permitted prior item.")
    terminal, events = c.events(source, reader, "turn.state")
    assert revoked and terminal["state"] == "failed" and terminal["code"] == "llm.interactive.history_read_scope_changed", (terminal, events[-5:])
    assert not any(event["kind"] == "approval.requested" for event in events)
    assert len(c.wires) == 4 and all(not wire_images(wire) for wire in c.wires[1:])


def test_same_project_foreign_read_waits_for_real_approval_then_forgets(conversation):
    c = conversation
    project = c.native("conversation.framework.project.create", title="Two distinct talks",
                       mutation_id=uuid4().hex)["project"]["project_id"]
    target, exact = c.session("Other talk", project=project)
    source, _ = c.session("Reader", project=project)
    c.scripts.append(lambda _: _answer())
    assert c.events(target, c.start(target, _EARLIER), "turn.state")[0]["state"] == "completed"

    def initial(wire):
        assert _EARLIER not in json.dumps(wire)
        return _read(wire, {"action": "history", "target": exact})

    def after(wire):
        result = _result(wire["messages"][-1])
        assert result["target"] == exact and any(row["text"] == _EARLIER for row in result["messages"])
        return _answer()

    c.scripts.extend([initial, after])
    turn = c.start(source, "Read precisely that other local chat.")
    card, rows = c.events(source, turn, "approval.requested")
    assert len(c.wires) == 2 and _EARLIER not in json.dumps(rows)
    proof = {key: card[key] for key in ("approval_id", "permission_revision", "action_sha256")}
    reply = c.native("conversation.framework.approval.resolve", **source, **proof, decision="approve")
    assert reply["status"] == "approved"
    terminal, rows = c.events(source, turn, "turn.state")
    assert terminal["state"] == "completed", (terminal, rows[-5:])
    assert sum(row["kind"] == "approval.requested" for row in rows) == 1 and _EARLIER not in json.dumps(rows)
    c.scripts.append(lambda _: _answer())
    assert c.events(source, c.start(source, _FOLLOW), "turn.state")[0]["state"] == "completed"
    assert _EARLIER not in json.dumps(c.wires[-1]) and not c.scripts


def test_history_exact_message_cursor_reads_long_text_across_utf8_boundaries(conversation):
    c = conversation
    scope, _ = c.session("Long older message")
    first = "record:" + "x" * (4095 - len("record:"))
    original = first + "\u754c" + "y" * 4500 + "exact original ending"
    c.scripts.append(lambda _: _answer())
    assert c.events(scope, c.start(scope, original), "turn.state")[0]["state"] == "completed"
    collected, sequence, offsets = [], [], []

    def page(wire):
        result = _result(wire["messages"][-1])
        assert result["sequence"] == sequence[0] and result["size_bytes"] == len(original.encode("utf-8"))
        assert result["offset"] == sum(len(part.encode("utf-8")) for part in collected)
        collected.append(result["content"])
        if result["next_offset"] is None:
            assert "".join(collected) == original
            return _answer()
        offsets.append(result["next_offset"])
        c.scripts.append(page)
        return _read(wire, {"action": "message", "sequence": sequence[0], "offset": offsets[-1]})

    def pick(wire):
        [result] = [row for row in _result(wire["messages"][-1])["messages"] if row["text"].startswith("record:")]
        assert result["text_truncated"] and not result["text"].endswith("exact original ending")
        sequence.append(result["sequence"])
        return _read(wire, {"action": "message", "sequence": sequence[0]})

    c.scripts.extend([lambda wire: _read(wire, {"action": "history"}), pick, page])
    terminal, events = c.events(scope, c.start(scope, "Read the end of the long prior record."), "turn.state")
    assert terminal["state"] == "completed" and not c.scripts and offsets[0] == 4095, (terminal, events[-5:])
    assert not any(row["kind"] == "approval.requested" for row in events)


def test_confirmed_generated_history_pages_past_first_eight_without_exposing_failed_outputs(native):
    from core.yichen_llm_workbench.v2.sequence_external_transport import _declaration, is_sequence_chart_ref

    host, gateway, _, session = native
    descriptor, = (ref for ref in _declaration()[2] if is_sequence_chart_ref(ref))
    gateway.extra_tool_refs = (descriptor,)
    scope, binding = session(None)
    data = image_bytes("PNG", "blue")
    turn = start(binding)
    attempt, _, settle = _attempt(binding, turn)
    rows = [host.publish_sequence_artifact(binding, descriptor, _commit_proof(data, attempt), f"figure-{i}.png", data)
            for i in range(10)]
    settle("succeeded")
    failed_attempt, _, settle_failed = _attempt(binding, turn)
    host.publish_sequence_artifact(binding, descriptor, _commit_proof(data, failed_attempt), "failed.png", data)
    settle_failed("failed")
    final = _final(binding, turn, "Confirmed generated copies")
    request = Target(**scope, owner_epoch=binding.owner_epoch)
    identity = {"owner_person_id": "local-person", "subject_id": "native-engineering-test", "workspace_id": "workspace",
                "identity_epoch": "fixture", "operation": "llm.interactive.events.read", "payload": scope}
    with host.invocation(identity):
        page = workbench_history(host, History(**request.model_dump(), after_sequence=0, limit=16), include_attachment_index=True)
        [message] = [row for row in page["messages"] if row["message_id"] == final["item_id"]]
        assert message["next_attachment_offset"] == 8
        assert [row["attachment_id"] for row in message["attachments"]] == [row["id"] for row in rows[:8]]
        live = host._local_workbench_history._message_attachments(request, message["sequence"])
        assert [row["attachment_id"] for row in live[message["next_attachment_offset"]:]] == [row["id"] for row in rows[8:]]


def test_raw_legacy_exchange_cannot_recover_foreign_body_or_provider_continuation():
    scope = SimpleNamespace(project_id=uuid4().hex, conversation_id=uuid4().hex, owner_epoch=0)
    read = tool_function_name(next(ref for ref, action in ACTION_REFS.items() if action == "history"))
    marker = "Raw other-conversation body from before the private write change."

    def entry(sequence, conversation_id, body):
        args = {"project_id": scope.project_id, "conversation_id": conversation_id, "owner_epoch": 0}
        uid = uuid4().hex
        exchange = (
            {"role": "assistant", "content": "", "tool_calls": [{"id": uid, "type": "function",
                "function": {"name": read, "arguments": json.dumps(args)}}]},
            {"role": "tool", "tool_call_id": uid, "content": json.dumps({"body": body})},
        )
        message = {**exchange_projection(exchange), PRIVATE_ITEM_ID: uid, PRIVATE_EXCHANGE: exchange}
        return RolloutEntry(RolloutRef((sequence,), "0" * 64, None, "exchange"), message)

    foreign = entry(1, uuid4().hex, marker)
    local = entry(2, scope.conversation_id, "Own history still available.")
    quoted = replace(foreign, ref=replace(foreign.ref, positions=(3,), kind="user"))
    snapshot = RolloutSnapshot(entries=(foreign, local, quoted))
    public = redact_archived_foreign_reads(snapshot, scope)
    concealed, unchanged, plain_text = public.entries
    assert marker in repr(snapshot.entries[0]) and marker not in repr(concealed)
    assert PRIVATE_ITEM_ID not in concealed.message and PRIVATE_EXCHANGE not in concealed.message
    assert json.loads(concealed.message["content"].split("\n", 1)[1])["result"] == RETAINED_RESULT
    assert unchanged is local and plain_text is quoted

