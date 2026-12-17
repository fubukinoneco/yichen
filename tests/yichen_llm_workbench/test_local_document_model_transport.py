from base64 import b64decode, b64encode
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
from time import monotonic, monotonic_ns
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
from core.yichen_llm_workbench.v2.local_document_transport import (
    HOST_OPERATION, HOST_ROUTE, LocalDocumentTransport, _declaration, local_document_operation,
    local_document_policy, run_local_document_effect,
)
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageHostError, GenericPackageTransportRequest

from tests.yichen_llm_workbench.channel_fixture import apply_fixture_channel
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _put_provider_payload, _runtime


INTENT = "a" * 32
OBSERVATION = "b" * 32
PNG = b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aZ1cAAAAASUVORK5CYII=")


def _ref(operation):
    return next(ref for ref in _declaration()[2] if local_document_operation(ref) == operation)


def _scope(binding):
    return {"owner_person_id": "owner", "subject_id": binding.subject_id, "workspace_id": "workspace",
            "identity_epoch": "c" * 32, "project_id": binding.project_id,
            "conversation_id": binding.conversation_id, "owner_epoch": binding.owner_epoch}


def test_local_document_uses_live_turn_receipt_and_does_not_redispatch_lost_act():
    calls, checked = [], []
    cancellation = Event()
    arguments = {"intent_id": INTENT, "observation_id": OBSERVATION, "action": {"kind": "click", "target": 0}}
    manifest = _declaration()[0]
    turn_id = "1" * 32
    descriptor = _ref("act")
    binding = InteractiveBinding("principal", "2" * 32, "3" * 32, "agent", 0, lambda *_: False,
        (), (descriptor,), lambda _: (), lambda _: None, lambda *_: 0, lambda *_: None)
    turn = SimpleNamespace(binding=binding, turn_id=turn_id, execution_id="interactive-" + turn_id)
    call = SimpleNamespace(descriptor_ref=descriptor, arguments=arguments)
    request = GenericPackageTransportRequest.create(operation="execute", package_id=manifest.package_id,
        package_version=manifest.package_version, package_digest=manifest.package_digest, handler_ref="local_document.act",
        host_operation=HOST_OPERATION, attempt_ref="attempt-test", idempotency_key="once", arguments=arguments,
        current_owner_epoch="owner-test", execution_id=turn.execution_id, generation=1, step_id="step-test",
        controller_request_sha256="d" * 64, timeout_ms=8000)
    control = ToolExecutionControl(request.execution_id, 1, request.step_id, request.attempt_ref,
        request.controller_request_sha256, monotonic_ns() + 8_000_000_000,
        SimpleNamespace(is_set=cancellation.is_set, reason_code="cancelled"), monotonic_ns,
        current_owner_epoch="owner-test")
    notified = Event()

    def send(**wire):
        assert wire["parent_request_id"] == HOST_ROUTE and wire["operation"] == HOST_OPERATION
        payload = wire["payload"]["payload"]
        calls.append(payload)
        if payload["request"]["operation"] == "act":
            cancellation.set()
            assert notified.wait(2)
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        if payload["request"]["operation"] == "cancel":
            notified.set()
            return {"status": "observed"}
        return {"status": "applied"}

    transport = LocalDocumentTransport(SimpleNamespace(request=send), scope=lambda *args: checked.append(args) or _scope(args[0]))

    def effect(_turn, _call, *, record, authorize_dispatch):
        assert authorize_dispatch()
        return transport.invoke(request, control=control)

    with pytest.raises(GenericPackageHostError, match="approved turn"):
        transport.invoke(request, control=control)
    failed = run_local_document_effect(effect, turn, call, record=None, authorize_dispatch=lambda: True).result
    assert failed.status == "outcome_unknown" and failed.executed is None and not failed.retryable
    with pytest.raises(GenericPackageHostError, match="approved turn"):
        run_local_document_effect(effect, turn, call, record=None, authorize_dispatch=lambda: True)
    cancellation.clear()
    query = GenericPackageTransportRequest.create(**{
        **request.model_dump(exclude={"request_sha256"}), "operation": "query", "arguments": {},
    })
    settled = transport.invoke(query, control=control).result
    assert settled.status == "succeeded" and settled.receipt_ref == failed.receipt_ref
    assert [item["request"]["operation"] for item in calls] == ["act", "cancel", "receipt"]
    assert all(item["source_turn_id"] == turn_id and item["operation_id"] == calls[0]["operation_id"] for item in calls)
    assert calls[1]["deadline_unix_ms"] == calls[0]["deadline_unix_ms"]
    assert checked == [(binding, turn_id, descriptor), (binding, turn_id, descriptor)]


def test_local_document_capture_crosses_real_workbench_artifact_and_provider_ports(tmp_path):
    capture_ref = _ref("capture")
    arguments = {"intent_id": INTENT, "observation_id": OBSERVATION}
    digest = sha256(PNG).hexdigest()
    native_calls, provider_calls = [], []

    def send(**wire):
        assert wire["parent_request_id"] == HOST_ROUTE and wire["operation"] == HOST_OPERATION
        payload = wire["payload"]["payload"]
        native_calls.append(payload)
        if payload["request"]["operation"] == "capture":
            assert payload["request"] == {"operation": "capture", **arguments}
            return {"status": "captured", "capture_id": payload["operation_id"], "sha256": digest,
                    "byte_length": len(PNG), "bytes_base64": b64encode(PNG).decode("ascii")}
        assert payload["request"] == {"operation": "capture_ack", **arguments,
            "capture_operation_id": native_calls[0]["operation_id"], "sha256": digest}
        return {"status": "acknowledged"}

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            provider_calls.append(wire)
            if len(provider_calls) == 1:
                [tool] = wire["tools"]
                reply = {"message": {"content": "", "tool_calls": [{"id": "local-document-capture", "type": "function",
                    "function": {"name": tool["function"]["name"], "arguments": json.dumps(arguments)}}]},
                    "finish_reason": "tool_calls"}
            else:
                reply = {"message": {"content": "Image received."}, "finish_reason": "stop"}
            body = json.dumps({"choices": [reply]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    runtime, *_ = _runtime(tmp_path, configured=False)
    runtime._host_gateway = SimpleNamespace(request=send)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def framework_factory(*, roots, model_options, tool_options):
        actor = FrameworkActor("principal", "workspace", core_admin=True)
        owner = ConversationFramework(roots.data_root.parent / "local-document-fixture", resolve_actor=lambda: actor,
            model_options=model_options, tool_options=lambda: tuple(ref for ref in tool_options() if ref == capture_ref),
            policy_capability=lambda _actor, _scope, ref, args: local_document_policy(ref, args))
        owner.local_document_tools_available = lambda: True  # Native isolation is tested separately.

        def native_scope(binding, turn_id, ref):
            assert owner.validate_binding(binding) and ref == capture_ref and len(turn_id) == 32
            return _scope(binding)

        owner.native_document_scope = native_scope
        return owner

    runtime._interactive_framework_factory = framework_factory

    def rpc(operation, payload):
        response = _call(runtime, operation, payload)
        assert response.failure is None, (operation, response.failure)
        return response.completed

    try:
        runtime.start()
        control = rpc("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        catalog = rpc("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="fixture-document-vision")
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="loopback-only")
        channel = setup["mutation"]["channel"]
        channel.update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        assert "vision_input" not in channel["models"][0]["capabilities"]
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert rpc("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "local-document-fixture-model",
            "expected_settings_revision": control["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model}})["disposition"] == "applied"
        assert capture_ref in runtime._interactive_tool_refs()
        session = rpc("conversation.framework.session.create", {"mutation_id": uuid4().hex, "title": "Document test",
            "permission_mode": "full", "project_id": None})["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        turn = rpc("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "Inspect the preview"})
        deadline = monotonic() + 15
        cursor = 0
        events = []
        terminal = None
        while terminal is None and monotonic() < deadline:
            page = rpc("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            events.extend(page["events"])
            terminal = next((item["payload"] for item in page["events"] if item["kind"] == "turn.state"
                and item["payload"].get("turn_id") == turn["turn_id"] and item["payload"]["state"] in
                {"completed", "failed", "interrupted", "unknown"}), None)
        assert terminal and terminal["state"] == "completed", (terminal, events[-8:])
        assert [item["request"]["operation"] for item in native_calls] == ["capture", "capture_ack"]
        assert all(item["source_turn_id"] == turn["turn_id"] and item["scope"] == {**scope, "owner_epoch": 0}
                   for item in native_calls)
        assert len(provider_calls) == 2
        images = [part["image_url"]["url"] for message in provider_calls[1]["messages"]
                  if isinstance(message.get("content"), list) for part in message["content"] if part["type"] == "image_url"]
        assert images == ["data:image/png;base64," + b64encode(PNG).decode("ascii")]
        assert "bytes_base64" not in json.dumps(events)
    finally:
        try:
            runtime.stop()
        finally:
            server.shutdown()
            server.server_close()
            thread.join(5)
