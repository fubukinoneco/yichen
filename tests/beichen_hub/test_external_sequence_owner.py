from __future__ import annotations

from base64 import b64decode
import json
from threading import Event, Thread
from time import monotonic, sleep
from uuid import uuid4

from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider
from core.beichen_hub.sequence_protocol.external_contract import (
    CHART_DESIGN_ID, MEDIA_PLAN_ID, ExternalSequenceScope, SequenceAck, SequenceChunk,
    SequenceDiscover, SequenceLookup, SequenceSubmit,
)
from core.beichen_hub.sequence_protocol.external_owner import ExternalSequenceOwner
from core.beichen_hub.sequence_protocol.invocation_journal import SQLiteProtocolInvocationJournal
from core.beichen_hub.sequence_protocol.media_reading import media_reading_protocol_provider
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime

from .test_data_chart_source_retention import ChartRunner, png_bytes
from .test_data_chart_documents import reading


def _scope(project="1" * 32, worker="workbench-worker-1"):
    return ExternalSequenceScope(owner_person_id="person", subject_id="native-principal", workspace_id="workspace",
        identity_epoch="2" * 32, project_id=project, conversation_id="3" * 32, owner_epoch=0,
        workbench_worker=worker)


def _owner(tmp_path, runner=None):
    node, renderer = tmp_path / "node.exe", tmp_path / "renderer.exe"
    node.touch()
    renderer.touch()
    runner = runner or ChartRunner()
    chart = DataChartService(tmp_path / "artifacts", runtime=ChartRuntime(node, renderer, tmp_path), runner=runner)
    chart.bind_native_materializer(lambda _: (_ for _ in ()).throw(AssertionError("Beichen reply owner used")))
    registry = AbilityProtocolRegistry(providers=(data_chart_protocol_provider(), media_reading_protocol_provider()))
    registry.start()
    journal = SQLiteProtocolInvocationJournal(tmp_path / "invocations.sqlite3")
    runtime = ProtocolRuntime(registry=registry, invocation_journal=journal)
    runtime.start()
    return ExternalSequenceOwner(runtime, chart, availability=lambda _protocol_id, _surface: True), runner, journal


def _submit(owner, scope, protocol, arguments):
    offer = owner.discover(SequenceDiscover(scope=scope))
    assert offer["state"] == "available", offer
    exported = next(item for item in offer["exports"] if item["protocol_id"] == protocol)
    return SequenceSubmit.model_validate({
        "scope": scope, "call_id": uuid4().hex, "attempt_ref": "attempt-workbench",
        "controller_request_sha256": "a" * 64, "grant_id": offer["grant_id"],
        "pin": exported["pin"], "protocol_id": protocol, "arguments": arguments,
    })


def _lookup(request, **changes):
    return SequenceLookup.model_validate(request.model_dump(include=set(SequenceLookup.model_fields)) | changes)


def _wait(owner, request):
    end = monotonic() + 5
    while monotonic() < end:
        result = owner.lookup(_lookup(request))
        if result["state"] not in {"accepted", "running"}:
            return result
        sleep(0.01)
    raise AssertionError(result)


def test_external_sequence_uses_real_owner_journal_and_isolates_project_and_attachment_egress(tmp_path):
    owner, renderer, journal = _owner(tmp_path)
    try:
        scope = _scope()
        plan = _submit(owner, scope, MEDIA_PLAN_ID, {"purpose": "audio_brief"})
        assert owner.submit(plan)["state"] == "accepted"
        result = _wait(owner, plan)
        assert result["state"] == "completed" and result["output"]["purpose"] == "audio_brief"
        assert "reading_plan" in result["output"] and "tool_directory" not in result["output"]
        assert renderer.calls == []
        record = journal.read("inv_" + plan.call_id)
        assert json.loads(record["caller_binding_json"])["kind"] == "workbench_external_sequence"
        assert record["parent_operation_id"] == "external-sequence:" + plan.call_id

        renderer.images = ["example"]
        chart = _submit(owner, scope, CHART_DESIGN_ID, {"request": {
            "action": "submit", "session": "chart",
            "registrations": [{"id": "example", "data": reading()["data"]}],
        }})
        assert owner.submit(chart)["state"] == "accepted"
        receipt = _wait(owner, chart)
        assert receipt["state"] == "completed", receipt
        assert len(renderer.calls) == 1
        [image] = receipt["attachments"]
        assert image["media_type"] == "image/png"
        assert "png" not in receipt["output"]["result"]["images"][0]
        assert "local_path" not in json.dumps(receipt)
        changed_scope = _lookup(chart, scope=_scope(project="4" * 32).model_dump())
        assert owner.lookup(changed_scope)["state"] == "absent"
        assert owner.lookup(_lookup(chart, scope=_scope(worker="worker-2").model_dump()))["state"] == "absent"
        assert owner.submit(chart)["state"] == "completed"
        chunk = SequenceChunk.model_validate(_lookup(chart).model_dump() | {
            "artifact_ref": image["artifact_ref"], "offset": 0, "length": image["size_bytes"],
        })
        assert b64decode(owner.chunk(chunk)["data_base64"]) == png_bytes()
        ack = SequenceAck.model_validate(_lookup(chart).model_dump() | {"artifacts": [image["artifact_ref"]]})
        assert owner.acknowledge(ack) == {"state": "acknowledged"}
        assert owner.acknowledge(ack) == {"state": "acknowledged"}
        assert owner.chunk(chunk) == {"state": "absent"}
        assert len(renderer.calls) == 1
        record = journal.read("inv_" + chart.call_id)
        assert record["status"] == "completed"
        assert "workbench_external_chart" in record["node_receipts_json"]
    finally:
        owner.close()


def test_external_sequence_stalled_chart_does_not_free_or_replay_its_worker(tmp_path):
    started, release = Event(), Event()

    class StalledRunner(ChartRunner):
        def run(self, command, **options):
            started.set()
            assert release.wait(3)
            return super().run(command, **options)

    owner, renderer, journal = _owner(tmp_path, StalledRunner())
    try:
        scope = _scope()
        request = _submit(owner, scope, CHART_DESIGN_ID, {"request": {
            "action": "navigate", "session": "chart", "trigger": "teaching",
            "trigger_evidence": "Requested chart", "need": "Compare values", "expected_gain": "Readable figure",
        }})
        assert owner.submit(request)["state"] == "accepted"
        assert started.wait(2)
        other = _submit(owner, _scope(project="4" * 32), MEDIA_PLAN_ID, {"purpose": "audio_detailed"})
        assert owner.submit(other)["state"] == "busy"
        assert owner.lookup(_lookup(request), cancel=True)["state"] == "running"
        assert owner.submit(other)["state"] == "busy"
        release.set()
        # A renderer return after cancellation is not a completed protocol.
        # Retain its durable effect receipt without granting an automatic replay.
        assert _wait(owner, request)["state"] == "outcome_unknown"
        record = journal.read("inv_" + request.call_id)
        assert record["status"] == "cancelled_partial"
        receipts = json.loads(record["node_receipts_json"])
        assert any(item["status"] == "completed" and
                   item["receipt"].get("receipt_type") == "workbench_external_chart"
                   for item in receipts)
        assert owner.submit(request)["state"] == "outcome_unknown"
        assert len(renderer.calls) == 1
        assert owner.submit(other)["state"] == "accepted"
        assert _wait(owner, other)["state"] == "completed"
    finally:
        release.set()
        owner.close()


def test_workbench_model_reaches_original_sequence_and_publishes_scoped_png(tmp_path):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    from core.conversation_framework.sequence_preference import (
        GET_SEQUENCE_PREFERENCE, SET_SEQUENCE_PREFERENCE, SequencePreference,
    )
    from core.shared.sequence_mcp_wire import MCP_BORROW_OPERATION
    from core.shared.sequence_skill_wire import SKILL_OPERATION
    from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
    from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
    from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION
    from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
    from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
    from core.yichen_llm_workbench.v2.sequence_external_transport import is_sequence_tool_ref
    from tests.yichen_llm_workbench.channel_fixture import apply_fixture_channel
    from yichen_llm_workbench.v2.test_sidecar_runtime import _call, _put_provider_payload, _runtime

    beichen_root = tmp_path / "beichen"
    beichen_root.mkdir()
    owner, renderer, journal = _owner(beichen_root)
    renderer.images = ["example"]
    calls, receipts, allowlists = [], [], []
    rendered = {"request": {"action": "submit", "session": "chart",
        "registrations": [{"id": "example", "data": reading()["data"]}]}}

    class NativePipe:
        available = True
        lose_next_submit_reply = False

        def request(self, *, parent_request_id, operation, payload, timeout_seconds):
            if operation in {BROWSER_SERVICE_HOST_OPERATION, MCP_BORROW_OPERATION, SKILL_OPERATION, SEQUENCE_CONTROL_ACCESS}:
                # This synthetic peer exposes just the original chart/media owner.
                assert payload.get('kind') in {None, 'offer', 'sequence_visibility'}
                return {'state': 'unavailable'}
            assert parent_request_id == "llm-workbench-conversation-sequence"
            assert operation == "llm.workbench.sequence.external"
            assert 0 < timeout_seconds <= 3.5
            kind = payload["kind"]
            scope = payload["scope"]
            assert scope["identity_epoch"] == "a" * 32 and scope["owner_epoch"] == 0
            assert "workbench_worker" not in scope
            body = {key: value for key, value in payload.items() if key not in ("kind", "scope")}
            body["scope"] = {**scope, "workbench_worker": "fixture-worker:1"}
            calls.append((kind, body))
            if kind == "discover":
                return owner.discover(SequenceDiscover.model_validate(body)) if self.available else {"state": "unavailable"}
            if kind == "submit":
                reply = owner.submit(SequenceSubmit.model_validate(body))
                if self.lose_next_submit_reply:
                    self.lose_next_submit_reply = False
                    assert reply["state"] == "accepted"
                    return {"state": "outcome_unknown"}
                return reply
            if kind == "read":
                return owner.lookup(SequenceLookup.model_validate(body))
            if kind == "cancel":
                return owner.lookup(SequenceLookup.model_validate(body), cancel=True)
            if kind == "chunk":
                return owner.chunk(SequenceChunk.model_validate(body))
            assert kind == "ack"
            return owner.acknowledge(SequenceAck.model_validate(body))

    class LoopbackProvider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            last = wire["messages"][-1]
            declarations = [item["function"] for item in wire.get("tools", ())
                            if item["function"]["description"].startswith((
                                "Design a data chart with the installed", "Read the installed media-reading plan",
                            ))]
            if last["role"] == "tool":
                receipts.append(json.loads(last["content"]))
                message, reason = {"content": "Observed the Sequence result"}, "stop"
            elif last["content"] in ("no export", "disabled"):
                assert declarations == []
                message, reason = {"content": "Ordinary conversation still works"}, "stop"
            else:
                assert len(declarations) == 2, declarations
                chart = last["content"] == "render"
                function = next(item for item in declarations
                                if ("request" in item["parameters"]["properties"]) == chart)
                message = {"content": "", "tool_calls": [{"id": "sequence_call", "type": "function",
                    "function": {"name": function["name"], "arguments": json.dumps(
                        rendered if chart else {"purpose": "audio_brief"})}}]}
                reason = "tool_calls"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), LoopbackProvider)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, *_ = _runtime(tmp_path, configured=False)
    gateway = NativePipe()
    runtime._host_gateway = gateway
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def host_factory(**kwargs):
        allowlists.append(kwargs["task_port_non_web_tool_refs"])
        return prepare_workbench_v2_production_host(**kwargs)

    runtime._host_factory = host_factory
    identity = {"owner_person_id": "person", "subject_id": "principal",
                "workspace_id": "workspace", "identity_epoch": "a" * 32}

    def call(operation, payload):
        response = _call(runtime, operation, payload)
        assert response.failure is None, (operation, response.failure, runtime._request_failure_diagnostics.recent(limit=3))
        return response.completed

    def native(operation, payload):
        return call("host.conversation.invoke", {**identity, "operation": operation, "payload": payload})

    def session(title, mode="full"):
        result = native("conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "title": title, "permission_mode": mode, "project_id": None,
        })["session"]
        return {"project_id": result["project_id"], "conversation_id": result["session"]["conversation_id"]}

    def wait(scope, turn, until):
        deadline = monotonic() + 15
        cursor = 0
        observed = []
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            observed.extend(item for item in page["events"] if item["payload"].get("turn_id") == turn["turn_id"])
            for event in observed:
                if until(event):
                    return event["payload"], observed
                if event["kind"] == "turn.state" and event["payload"]["state"] in ("failed", "unknown", "interrupted"):
                    raise AssertionError((event, [kind for kind, _ in calls]))
        raise AssertionError(observed)

    def terminal(scope, turn):
        _, events = wait(scope, turn, lambda e: e["kind"] == "turn.state" and e["payload"]["state"] == "completed")
        return next(item["payload"]["state"] for item in events if item["kind"] == "sequence.state")

    def start(scope, text):
        request = {**scope, "request_id": uuid4().hex, "text": text}
        return request, native("llm.interactive.turn.start", request)

    try:
        runtime.start()
        control = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        catalog = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="sequence-loopback-model")
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="fixture-loopback-only")
        setup["mutation"]["channel"].update(
            adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"},
        )
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "sequence-loopback-default-model",
            "expected_settings_revision": control["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model},
        })["disposition"] == "applied"
        assert sum(map(is_sequence_tool_ref, runtime._interactive_tool_refs())) == 2
        assert allowlists and not any(is_sequence_tool_ref(ref)
                                     for ports in allowlists for refs in ports.values() for ref in refs)
        assert native(GET_SEQUENCE_PREFERENCE, {}) == {"enabled": True, "revision": 0}
        origin, foreign = session("Owner", "user_approval"), session("Foreign")
        assert not calls, "configuration and reads must not contact Sequence"
        assert terminal(origin, start(origin, "plan")[1]) == "available"
        assert receipts[-1]["result"]["output"]["purpose"] == "audio_brief"
        assert not renderer.calls

        request, turn = start(origin, "render")
        approval, _ = wait(origin, turn, lambda e: e["kind"] == "approval.requested")
        assert approval["mode"] == "user_approval" and approval["preview"]["chart_stage"] == "submit"
        assert not renderer.calls
        native("conversation.framework.approval.resolve", {
            **origin, "decision": "approve",
            **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")},
        })
        assert terminal(origin, turn) == "available"
        assert native("llm.interactive.turn.start", request) == turn
        assert len(renderer.calls) == 1
        assert receipts[-1]["result"]["state"] == "completed", receipts
        [row] = native("conversation.framework.attachment.list", origin)["attachments"]
        assert row["name"] == "example.png" and row["kind"] == "copy"
        preview = native("conversation.framework.attachment.preview", {**origin, "attachment_id": row["id"]})
        assert b64decode(preview["bytes_base64"]) == png_bytes()
        assert native("conversation.framework.attachment.list", foreign)["attachments"] == []
        for kind, body in calls:
            assert all(body["scope"][key] == value for key, value in origin.items())
            if kind == "submit":
                assert journal.read("inv_" + body["call_id"])["status"] == "completed"
        assert [kind for kind, _ in calls].count("submit") == 2
        assert [kind for kind, _ in calls].count("ack") == 1

        gateway.available = False
        assert terminal(foreign, start(foreign, "no export")[1]) == "unavailable"
        call_count = len(calls)
        assert native(SET_SEQUENCE_PREFERENCE, {"enabled": False, "expected_revision": 0}) == {
            "enabled": False, "revision": 1,
        }
        assert terminal(origin, start(origin, "disabled")[1]) == "disabled"
        assert len(calls) == call_count
        persisted = SequencePreference(runtime._roots.data_root / "conversation_framework")
        assert persisted.get() == {"enabled": False, "revision": 1}
        assert native(SET_SEQUENCE_PREFERENCE, {"enabled": True, "expected_revision": 1}) == {
            "enabled": True, "revision": 2,
        }
        gateway.available = True
        gateway.lose_next_submit_reply = True
        request, uncertain = start(foreign, "plan")
        _, _ = wait(foreign, uncertain, lambda e: e["kind"] == "turn.state" and e["payload"]["state"] == "unknown")
        assert native("llm.interactive.turn.start", request) == uncertain
        submits = [body for kind, body in calls if kind == "submit"]
        assert len(submits) == 3 and submits[-1]["scope"]["conversation_id"] == foreign["conversation_id"]
        assert len(renderer.calls) == 1  # Never resubmit the chart or the lost read-plan call.
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)
            owner.close()
