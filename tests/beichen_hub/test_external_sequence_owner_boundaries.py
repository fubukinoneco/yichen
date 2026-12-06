from __future__ import annotations

import json
from base64 import b64decode
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from time import monotonic
from uuid import uuid4

import pytest

from core.beichen_hub.contracts import AbilityProtocol
from core.beichen_hub.sequence_protocol import external_owner
from core.beichen_hub.sequence_protocol.external_contract import (
    CHART_DESIGN_ID, MEDIA_PLAN_ID, SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE,
    SequenceAck, SequenceChunk, SequenceDiscover, SequenceLookup, SequenceSubmit,
)
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry, RuntimeAbilityProtocolProvider
from core.conversation_framework.sequence_preference import SET_SEQUENCE_PREFERENCE
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sequence_external_transport import is_sequence_tool_ref
from tests.yichen_llm_workbench.channel_fixture import apply_fixture_channel
from yichen_llm_workbench.v2.test_sidecar_runtime import _call, _put_provider_payload, _runtime

from .test_data_chart_documents import reading
from .test_data_chart_source_retention import png_bytes
from .test_external_sequence_owner import _lookup, _owner, _scope, _submit, _wait


_PLAN = {"purpose": "audio_brief"}
_IDENTITY = {"owner_person_id": "person", "subject_id": "principal", "workspace_id": "workspace",
             "identity_epoch": "a" * 32}
_START = "llm.interactive.turn.start"
_APPROVE = "conversation.framework.approval.resolve"


def _chart_arguments():
    return {"request": {"action": "submit", "session": "chart",
                        "registrations": [{"id": "example", "data": reading()["data"]}]}}


@pytest.fixture
def sequence_owner(tmp_path):
    root = tmp_path / "beichen"
    root.mkdir()
    owner, renderer, journal = _owner(root)
    try:
        yield owner, renderer, journal
    finally:
        owner.close()
        owner.runtime.stop()
        owner.runtime.registry.stop()


def test_expired_and_foreign_grants_do_not_start_a_call_or_grant_receipt_access(sequence_owner, monkeypatch):
    owner, renderer, journal = sequence_owner
    now = [1000.0]
    monkeypatch.setattr(external_owner, "monotonic", lambda: now[0])
    scope = _scope()
    plan = _submit(owner, scope, MEDIA_PLAN_ID, _PLAN)
    renderer.images = ["example"]
    chart = _submit(owner, scope, CHART_DESIGN_ID, _chart_arguments())
    changed_scopes = [
        scope.model_dump() | change for change in (
            {"project_id": "4" * 32}, {"conversation_id": "5" * 32}, {"identity_epoch": "6" * 32},
            {"owner_epoch": 1}, {"workbench_worker": "workbench-worker-2"},
        )
    ]
    for foreign in changed_scopes:
        assert owner.submit(SequenceSubmit.model_validate(chart.model_dump() | {"scope": foreign})) == {
            "state": "rejected", "code": "external_sequence.grant_unavailable",
        }
    assert journal.health()["records"] == 0 and renderer.calls == []

    now[0] += external_owner._GRANT_SECONDS - 1
    assert owner.submit(chart)["state"] == "accepted"
    completed = _wait(owner, chart)
    assert completed["state"] == "completed"
    [image] = completed["attachments"]
    original = _lookup(chart).model_dump()
    byte_range = {"artifact_ref": image["artifact_ref"], "offset": 0, "length": image["size_bytes"]}
    chunk = SequenceChunk.model_validate(original | byte_range)
    for foreign in [*(original | {"scope": scope} for scope in changed_scopes),
                    original | {"attempt_ref": "another-attempt"},
                    original | {"controller_request_sha256": "b" * 64}]:
        assert owner.lookup(SequenceLookup.model_validate(foreign)) == {"state": "absent"}
        assert owner.chunk(SequenceChunk.model_validate(foreign | byte_range)) == {"state": "absent"}
        assert owner.acknowledge(SequenceAck.model_validate(foreign | {"artifacts": [image["artifact_ref"]]})) == {
            "state": "absent",
        }
    assert b64decode(owner.chunk(chunk)["data_base64"]) == png_bytes()

    now[0] += 1  # The grant is now expired; an admitted receipt has its own lifetime.
    assert owner.submit(plan) == {"state": "rejected", "code": "external_sequence.grant_unavailable"}
    assert owner.lookup(_lookup(plan)) == {"state": "absent"}
    assert owner.lookup(_lookup(chart)) == completed
    assert owner.submit(chart) == completed
    assert journal.read("inv_" + plan.call_id) is None and len(renderer.calls) == 1

    now[0] += external_owner._RECEIPT_SECONDS - 1
    assert owner.lookup(_lookup(chart)) == {"state": "absent"}
    assert owner.chunk(chunk) == {"state": "absent"}
    assert journal.read("inv_" + chart.call_id)["status"] == "completed"


def test_changed_installed_definition_is_not_disclosed_or_run_from_an_old_pin(sequence_owner):
    owner, renderer, journal = sequence_owner
    registry = owner.runtime.registry
    source = RuntimeAbilityProtocolProvider()
    for protocol_id in (CHART_DESIGN_ID, MEDIA_PLAN_ID):
        source.register(registry.get(protocol_id))
    registry.stop()
    owner.runtime.registry = registry = AbilityProtocolRegistry(providers=(source,))
    registry.start()
    request = _submit(owner, _scope(), CHART_DESIGN_ID, _chart_arguments())
    invalid = SequenceSubmit.model_validate(request.model_dump() | {
        "pin": request.pin.model_dump() | {"definition_hash": "0" * 64},
    })
    assert owner.submit(invalid) == {"state": "rejected", "code": "external_sequence.input_or_pin_invalid"}

    current = registry.get(CHART_DESIGN_ID)
    replacement = AbilityProtocol.model_validate(current.model_dump() | {"description": "Different installed chart."})
    source.unregister(CHART_DESIGN_ID)
    source.register(replacement)
    registry.reload()
    assert registry.pin(registry.get(CHART_DESIGN_ID)) != request.pin
    offer = owner.discover(SequenceDiscover(scope=request.scope))
    assert [item["protocol_id"] for item in offer["exports"]] == [MEDIA_PLAN_ID]

    # Discovery is only an offer. Deny new admission before a receipt exists
    # when the installed graph no longer matches that offer's pin.
    assert owner.submit(request) == {"state": "unavailable"}
    assert owner.lookup(_lookup(request)) == {"state": "absent"}
    assert journal.read("inv_" + request.call_id) is None and renderer.calls == []
    assert owner.submit(request) == {"state": "unavailable"}


class _NativeSequencePipe:
    """Replace only Desktop transport; keep the real grant and Sequence owner."""

    def __init__(self, owner):
        self.owner = owner
        self.calls = []
        self.malformed_for = None

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert (parent_request_id, operation) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION)
        assert 0 < timeout_seconds <= 3.5
        assert "workbench_worker" not in payload["scope"]
        self.calls.append(deepcopy(payload))
        body = {key: value for key, value in payload.items() if key not in {"kind", "scope"}}
        body["scope"] = {**payload["scope"], "workbench_worker": "fixture-worker:1"}
        if payload["kind"] == "discover":
            reply = self.owner.discover(SequenceDiscover.model_validate(body))
            if reply["state"] == "available" and payload["scope"]["conversation_id"] == self.malformed_for:
                chart, plan = sorted(reply["exports"], key=lambda item: item["protocol_id"])
                assert (chart["protocol_id"], plan["protocol_id"]) == (CHART_DESIGN_ID, MEDIA_PLAN_ID)
                reply = deepcopy(reply)
                reply["exports"] = [chart | {"pin": chart["pin"] | {"ref_id": MEDIA_PLAN_ID}},
                                    plan | {"effect": "owned_chart"}]
            return reply
        if payload["kind"] == "submit":
            return self.owner.submit(SequenceSubmit.model_validate(body))
        if payload["kind"] in {"read", "cancel"}:
            return self.owner.lookup(SequenceLookup.model_validate(body), cancel=payload["kind"] == "cancel")
        if payload["kind"] == "chunk":
            return self.owner.chunk(SequenceChunk.model_validate(body))
        assert payload["kind"] == "ack"
        return self.owner.acknowledge(SequenceAck.model_validate(body))

def test_midturn_preference_and_identity_reject_dispatch_and_malformed_offer_is_not_disclosed(tmp_path, sequence_owner):
    owner, renderer, journal = sequence_owner
    gateway = _NativeSequencePipe(owner)
    provider_turns = []
    tool_results = []

    class LoopbackProvider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            last = request["messages"][-1]
            exports = [item["function"] for item in request.get("tools", ())
                       if item["function"]["description"].startswith((
                           "Design a data chart with the installed", "Read the installed media-reading plan",
                       ))]
            if last["role"] == "tool":
                tool_results.append(json.loads(last["content"]))
                message, reason = {"content": "The local turn continued."}, "stop"
            else:
                provider_turns.append((last["content"], len(exports)))
                if last["content"] != "Ask for a chart" or not exports:
                    message, reason = {"content": "Ordinary conversation still works."}, "stop"
                else:
                    function = next(item for item in exports if "request" in item["parameters"]["properties"])
                    message = {"content": "", "tool_calls": [{"id": "sequence_chart", "type": "function",
                        "function": {"name": function["name"], "arguments": json.dumps(_chart_arguments())}}]}
                    reason = "tool_calls"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    runtime, *_ = _runtime(tmp_path, configured=False)
    runtime._host_gateway = gateway
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime._interactive_tool_filter = is_sequence_tool_ref
    runtime._enable_plugin_mcp = False
    server = ThreadingHTTPServer(("127.0.0.1", 0), LoopbackProvider)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()

    def call(operation, payload):
        response = _call(runtime, operation, payload)
        assert response.failure is None, (operation, response.failure, runtime._request_failure_diagnostics.recent(limit=3))
        return response.completed

    def native(operation, payload):
        return call("host.conversation.invoke", {**_IDENTITY, "operation": operation, "payload": payload})

    def session(title):
        created = native("conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "title": title, "permission_mode": "user_approval", "project_id": None,
        })["session"]
        return {"project_id": created["project_id"], "conversation_id": created["session"]["conversation_id"]}

    def wait(scope, turn, kind, *, state=None):
        cursor = 0
        deadline = monotonic() + 15
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            for event in page["events"]:
                payload = event["payload"]
                if payload.get("turn_id") != turn["turn_id"]:
                    continue
                if event["kind"] == kind and (state is None or payload.get("state") == state):
                    return payload
                if event["kind"] == "turn.state" and payload["state"] in {"failed", "unknown", "interrupted"}:
                    raise AssertionError((event, gateway.calls))
        raise AssertionError((scope, turn, kind, state, gateway.calls))

    try:
        runtime.start()
        control = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        catalog = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="sequence-boundary-loopback")
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="fixture-loopback-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "sequence-boundary-default-model",
            "expected_settings_revision": control["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")},
        })["disposition"] == "applied"

        origin = session("Original")
        original_request = {**origin, "request_id": uuid4().hex, "text": "Ask for a chart"}
        turn = native(_START, original_request)
        approval = wait(origin, turn, "approval.requested")
        assert approval["preview"]["chart_stage"] == "submit"
        assert provider_turns == [("Ask for a chart", 2)]
        decision = {**origin, "decision": "approve",
                    **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")}}
        for operation, payload in [(_APPROVE, decision), (_START, original_request | {"request_id": uuid4().hex})]:
            reply = _call(runtime, "host.conversation.invoke", {**_IDENTITY, "identity_epoch": "b" * 32,
                "operation": operation, "payload": payload})
            assert reply.failure == ("conversation.framework.native_identity_changed", False)
        assert [item["kind"] for item in gateway.calls] == ["discover"]

        assert native(SET_SEQUENCE_PREFERENCE, {"enabled": False, "expected_revision": 0}) == {
            "enabled": False, "revision": 1,
        }
        assert native(_APPROVE, decision)["status"] == "approved"
        wait(origin, turn, "tool.state", state="denied")
        wait(origin, turn, "turn.state", state="completed")
        assert tool_results and tool_results[-1]["executed"] is False
        assert [item["kind"] for item in gateway.calls] == ["discover"]

        assert native(SET_SEQUENCE_PREFERENCE, {"enabled": True, "expected_revision": 1})["revision"] == 2
        other = session("Malformed")
        gateway.malformed_for = other["conversation_id"]
        bad = native(_START, {**other, "request_id": uuid4().hex, "text": "Offer validation"})
        wait(other, bad, "sequence.state", state="unavailable")
        wait(other, bad, "turn.state", state="completed")
        assert provider_turns[-1] == ("Offer validation", 0)
        assert [(item["kind"], item["scope"]["conversation_id"]) for item in gateway.calls] == [
            ("discover", origin["conversation_id"]), ("discover", other["conversation_id"]),
        ]
        assert journal.health()["records"] == 0 and renderer.calls == []
    finally:
        try:
            runtime.stop()
        finally:
            server.shutdown()
            server.server_close()
            worker.join(5)
