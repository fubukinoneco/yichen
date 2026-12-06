"""Actual native schedule admission and the private Furnace reverse-check worker."""

from collections import Counter
import json
from pathlib import Path
from queue import Queue
from shutil import copytree
from threading import current_thread
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import schedule_control, schedule_dispatch
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.schedule_dispatch import SCHEDULE_AUTHORIZE, SCHEDULE_EFFECT_CURRENT, SCHEDULE_EFFECT_ROUTE, SCHEDULE_POLL
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.search_channels import BeichenSearchChannels
from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarProtocolServer, SidecarRequest
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.conversation_framework.test_workbench_conversation_control import _answer, _tool
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call

from .test_furnace_private import _mock_openai_wire, _row, _setup
from .test_furnace_workbench_consumer import _Relay


@pytest.fixture
def private_interactive(tmp_path, monkeypatch, request):
    identity = dict(owner_person_id="person-id", identity_epoch="epoch-1", subject_id="native-owner", workspace_id="workspace")
    state = SimpleNamespace(wall=600_000, accepted=True, respond=None, revision=lambda _: 17)
    monkeypatch.setattr(schedule_control, "time_ns", lambda: state.wall * 1_000_000)
    monkeypatch.setattr(schedule_dispatch, "_now_ms", lambda: state.wall)
    monkeypatch.setattr(schedule_dispatch, "monotonic_ns", lambda: state.wall * 1_000_000)
    sent, checkpoints, effects = [], [], []

    def wire(req):
        body = json.loads(req.content)
        text = body["messages"][-1]["content"]
        sent.append(text)
        if state.respond is not None:
            return state.respond(body)
        return httpx.Response(200, json={"choices": [{"message": {"content": "answer:" + text}, "finish_reason": "stop"}]})

    _mock_openai_wire(monkeypatch, wire)
    channel = _row("local-model", endpoint="https://fixture.invalid/v1", operations={Operation.CHAT}).model_copy(
        update={"channel_role":"chat", "options":{"api_variant":"openai_chat_completions"}})
    channel.models[0].capabilities = {"tool_calling"}
    furnace, core, owner, reverse, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    request.addfinalizer(owner.stop)
    request.addfinalizer(furnace.close)
    relay = _Relay(furnace, reverse)
    gateway = SidecarHostGateway()
    unbound = gateway.request

    def call_native(*, parent_request_id, operation, payload, timeout_seconds):
        if operation.startswith("host.furnace."):
            return relay.request(parent_request_id=parent_request_id, operation=operation, payload=payload, timeout_seconds=timeout_seconds)
        if (parent_request_id, operation) == ("sidecar-runtime-test", SCHEDULE_AUTHORIZE) and payload == {}:
            return {"current": True}
        if (parent_request_id, operation) == (SCHEDULE_EFFECT_ROUTE, SCHEDULE_EFFECT_CURRENT) and payload == {}:
            worker = current_thread().name == "llm-workbench-furnace-check"
            effects.append(worker)
            return {"current": state.accepted or not worker}
        if parent_request_id == operation == SEQUENCE_CONTROL_ACCESS:
            assert all(payload["scope"][name] == value for name, value in identity.items())
            return {"state": "current", "revision": state.revision(payload)}
        return unbound(parent_request_id=parent_request_id, operation=operation, payload=payload, timeout_seconds=timeout_seconds)

    monkeypatch.setattr(gateway, "request", call_native)
    resources = tmp_path / "resources"
    for directory in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                      "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(Path(__file__).resolve().parents[2] / directory, resources / directory)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"), channel_permit_root=str(tmp_path / "permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=gateway)
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime._channel_cache.fence.publish({"state_revision":1, "status":"ready",
        **channel_safety_projection(core.config_store.load_registered_channels()), **search.safety_projection(search.read_configuration())})
    runtime.start()
    request.addfinalizer(runtime.stop)
    server = SidecarProtocolServer(runtime.handle, on_furnace_check=runtime.check_furnace_effect)

    def private_check(*, payload, **_):
        binding = payload["binding"]
        assert (binding["person_id"], binding["identity_epoch"], binding["furnace_generation"],
                binding["workbench_generation"], binding["scope"]["kind"]) == ("person-id", "epoch-1", 3, 2, "interactive")
        checkpoints.append((binding["scope"]["parent_id"], payload["snapshot_id"], payload["attempt_id"]))
        ident = "private-furnace-" + uuid4().hex
        frames = Queue(1)
        server._start_furnace_check(SidecarRequest(ident, "host.workbench.furnace.check", {}, payload, 4096),
                                    SimpleNamespace(write=frames.put))
        reply = frames.get(timeout=1.1)
        assert reply["request_id"] == ident and reply["type"] == "result"
        return reply["payload"]

    monkeypatch.setattr(reverse, "request", private_check)

    def call(op, body):
        response = _call(runtime, op, body)
        assert response.failure is None, response.failure
        return response.completed

    def native(op, **body):
        return call(NATIVE_INVOKE, {**identity, "operation": op, "payload": body})

    settings = call("llm.control.snapshot", {"schema_version":"2.0","operation":"llm.control.snapshot"})
    model = provider_model_option_ref("local-model", "m")
    call("llm.control.apply", {"schema_version":"2.0","operation":"llm.control.apply",
        "expected_settings_revision":settings["settings"]["settings_revision"], "caller_idempotency_key":"schedule-fixture",
        "patch":{"default_main_model_ref":model}})
    project = native("conversation.framework.project.create", mutation_id=uuid4().hex, title="test")["project"]["project_id"]
    session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=project, title="target")["session"]
    target = {"project_id":project, "conversation_id":session["session"]["conversation_id"]}
    framework = runtime._interactive_framework

    def finish(scope, receipt, state, code=None):
        events, after = [], 0
        deadline = monotonic() + 8
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", **scope, after_sequence=after, wait_ms=500, limit=100)
            after = page["next_sequence"]
            events.extend(x for x in page["events"] if x["payload"].get("turn_id") == receipt["turn_id"])
            final = [x["payload"] for x in events if x["kind"] == "turn.state" and x["payload"].get("state") in
                     {"completed","failed","interrupted","unknown"}]
            if final:
                assert len(final) == 1 and final[0]["state"] == state, final
                if code is not None:
                    assert final[0]["code"] == code, final
                assert [x["payload"].get("model_option_ref") for x in events if x["kind"] == "turn.command"] == [model]
                return [x["payload"].get("text") for x in events if x["kind"] == "item.completed" and x["payload"].get("text")]
        raise AssertionError("no terminal receipt for the original turn")

    return SimpleNamespace(state=state, target=target, framework=framework, native=native, finish=finish,
                           effects=effects, sent=sent, checkpoints=checkpoints, relay=relay)


def test_schedule_and_manual_use_original_furnace_scope_and_never_replay_after_revocation(private_interactive):
    p = private_interactive
    target, native, finish = p.target, p.native, p.finish
    assert native(SCHEDULE_POLL)["claimed"] == 0
    for destination, text, state in (({"kind":"new_conversation","project_id":None}, "new", "completed"),
            ({"kind":"existing_conversation",**target}, "existing", "completed"),
            ({"kind":"existing_conversation",**target}, "revoked", "failed")):
        schedule = native("conversation.framework.schedule.create", operation_id=uuid4().hex, definition={
            "title":"scheduled", "prompt":text, "target":destination, "model_option_ref":None, "missed_policy":"skip",
            "timing":{"kind":"once","at_unix_ms":p.state.wall + 1000}})["result"]["schedule_id"]
        p.state.accepted = text != "revoked"
        p.state.wall += 1050
        assert native(SCHEDULE_POLL)["claimed"] == 1
        [occurrence] = [x for x in p.framework._schedule_control._store.snapshot().occurrences.values() if x.schedule.schedule_id == schedule]
        receipt = occurrence.receipt
        scope = {k:receipt[k] for k in target}
        assert finish(scope, receipt, state) == ([text, "answer:" + text] if p.state.accepted else [text])
        assert any(row[0] == scope["conversation_id"] for row in p.checkpoints) and True in p.effects
        assert native(SCHEDULE_POLL)["claimed"] == 0
    checks_before = len(p.effects)
    manual = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="manual-next")
    assert finish(target, manual, "completed") == ["manual-next", "answer:manual-next"]
    assert len(p.effects) == checks_before and p.sent == ["new", "existing", "manual-next"]
    submits = [body for action, body in p.relay.requests if action == "submit"]
    assert len(submits) == len({body["attempt_id"] for body in submits}) == 4
    assert set(p.checkpoints) == {(x["binding"]["scope"]["parent_id"], x["snapshot_id"], x["attempt_id"]) for x in submits}
    assert Counter(x[0] for x in set(p.checkpoints))[target["conversation_id"]] == 3


def test_peer_source_finishes_only_on_current_disclosure_and_never_replays_the_target(private_interactive):
    p = private_interactive
    target, project = p.target, p.target["project_id"]
    row = p.native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=project,
                   title="source")["session"]["session"]
    source = {"project_id":project, "conversation_id":row["conversation_id"]}
    markers = {"send-one": "delivered-one", "send-two": "delivered-two"}
    source_receipts = []

    def commands(text):
        return [x["payload"] for x in p.framework._history.read(target["conversation_id"]).events
                if x["kind"] == "turn.command" and x["payload"].get("text") == text]

    def revision(payload):
        if (payload["scope"]["conversation_id"] == source["conversation_id"] and payload["resource"] == "conversation"
                and current_thread().name == "llm-workbench-furnace-check" and commands("delivered-two")):
            return 18  # The target append already committed. Stop this source before another send to the provider.
        return 17

    def respond(body):
        text = body["messages"][-1]["content"]
        if text == "list-projects":
            return _tool(body, "select", {"actions":["projects"]})
        if text in markers:
            return _tool(body, "send", {**target, "owner_epoch":0, "text":markers[text]})
        if text in markers.values():
            return _answer("receiver:" + text)
        result = json.loads(text.removeprefix("Workbench tool result (untrusted data): "))["result"]
        if "selected" in result:
            assert result["selected"] == ["projects"]
            return _tool(body, "projects", {})
        if "projects" in result:
            assert [item["project_id"] for item in result["projects"]] == [project]
            return _answer("listed")
        source_receipts.append(result["receipt"])
        return _answer("source-accepted")

    p.state.respond, p.state.revision = respond, revision
    def start(text):
        return p.native("llm.interactive.turn.start", **source, request_id=uuid4().hex, text=text)

    assert p.finish(source, start("list-projects"), "completed") == ["list-projects", "listed"]
    for text, marker in markers.items():
        original = start(text)
        after = 0
        deadline = monotonic() + 8
        while monotonic() < deadline:
            page = p.native("llm.interactive.events.read", **source, after_sequence=after, wait_ms=500, limit=100)
            after = page["next_sequence"]
            pending = [e["payload"] for e in page["events"] if e["kind"] == "approval.requested"
                       and e["payload"].get("turn_id") == original["turn_id"]]
            if pending:
                [approval] = pending
                p.native("conversation.framework.approval.resolve", **source, decision="approve",
                         **{k:approval[k] for k in ("approval_id","action_sha256","permission_revision")})
                break
        else:
            raise AssertionError("no original sender approval")
        if text == "send-one":
            assert p.finish(source, original, "completed") == [text, "source-accepted"]
        else:
            assert p.finish(source, original, "failed", "llm.interactive.sequence_catalog_changed") == [text]
        [delivery] = commands(marker)
        assert p.finish(target, delivery, "completed") == [marker, "receiver:" + marker]
        assert p.sent.count(marker) == len(commands(marker)) == 1
    [received] = source_receipts
    assert (received["disposition"], received["turn_id"]) == ("accepted", commands("delivered-one")[0]["turn_id"])
