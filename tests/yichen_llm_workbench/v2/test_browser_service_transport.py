from __future__ import annotations

from base64 import b64decode, b64encode
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Thread
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.conversation_framework import ConversationFramework, FrameworkActor
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, _ToolArgumentsRejected
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
from core.yichen_llm_workbench.v2.browser_service_transport import (
    BROWSER_SERVICE_HOST_OPERATION,
    BROWSER_SERVICE_HOST_ROUTE,
    CONVERSATION_BROWSER_HOST_ROUTE,
    SidecarBrowserServiceTransport,
    conversation_browser_descriptor,
    conversation_browser_policy,
    run_conversation_browser_effect,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    GenericPackageHostError,
    GenericPackageTransportRequest,
)
from core.yichen_llm_workbench.v2.managed_package_declarations import (
    _BINARY_ARTIFACT_LIMITS,
    beichen_target_managed_package_declaration,
    browser_service_managed_package_declaration,
    resource_structure_managed_package_declaration,
)

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


class _NeverCancelled:
    reason_code = None

    def is_set(self):
        return False

    def checkpoint_deadline(self):
        return None


def _profile_by_handler(declaration):
    by_ref = {profile.profile_ref: profile for profile in declaration.profiles}
    return {
        binding.handler_ref: by_ref[binding.profile_ref]
        for binding in declaration.mutation.entry.profile_bindings
    }


def test_managed_file_profiles_reserve_the_standard_result_lifecycle():
    resource_root = Path(__file__).resolve().parents[3]
    declarations = (
        beichen_target_managed_package_declaration(resource_root),
        resource_structure_managed_package_declaration(resource_root),
    )

    for declaration in declarations:
        profiles = _profile_by_handler(declaration)
        for tool in declaration.manifest.tools:
            reservation = profiles[tool.handler_ref].reservation
            assert reservation.artifact_bytes == 2 * tool.max_result_bytes
            assert reservation.model_projection_bytes == 2 * 32 * 1024
            assert reservation.ui_projection_bytes == 2 * 12 * 1024
            assert reservation.database_write_bytes == (
                2 * tool.max_result_bytes + 2 * 12 * 1024
            )
            assert reservation.step_working_set_bytes == 2 * tool.max_result_bytes


def test_browser_profiles_keep_backend_costs_and_standard_result_storage():
    declaration = browser_service_managed_package_declaration(
        Path(__file__).resolve().parents[3]
    )
    profiles = _profile_by_handler(declaration)

    for tool in declaration.manifest.tools:
        binary_bytes = _BINARY_ARTIFACT_LIMITS.get(tool.handler_ref, 0)
        reservation = profiles[tool.handler_ref].reservation
        assert reservation.artifact_bytes == (
            2 * tool.max_result_bytes + binary_bytes
        )
        assert reservation.model_projection_bytes == 2 * 32 * 1024
        assert reservation.ui_projection_bytes == 2 * 12 * 1024
        assert reservation.database_write_bytes == (
            2 * tool.max_result_bytes + binary_bytes + 2 * 12 * 1024
        )
        assert reservation.step_working_set_bytes == (
            2 * tool.max_result_bytes + binary_bytes
        )


class _Gateway:
    def __init__(
        self,
        *,
        response: dict[str, object] | None = None,
        fail_release_once: bool = False,
    ):
        self.calls = []
        self.response = response if response is not None else _browser_response()
        self.fail_release_once = fail_release_once

    def request(self, **kwargs):
        self.calls.append(kwargs)
        if (
            kwargs["payload"].get("kind") == "release_execution"
            and self.fail_release_once
        ):
            self.fail_release_once = False
            raise SidecarHostGatewayError("browser_service.surface_cleanup_required")
        return {
            "state": "completed",
            "response": self.response,
            "attachments": [],
        }


def _browser_response(
    *,
    disposition: str = "succeeded",
    outcome_known: bool | None = None,
    receipt_ref: str = "browser-receipt-transport-test",
) -> dict[str, object]:
    return {
        "outcome": {
            "status": "succeeded",
            "data": {
                "context": {
                    "disposition": disposition,
                    "outcome_known": (
                        disposition != "outcome_unknown"
                        if outcome_known is None
                        else outcome_known
                    ),
                    "receipt_ref": receipt_ref,
                }
            },
        }
    }


def _request(handler_ref: str = "browser_service.acquire"):
    return GenericPackageTransportRequest.create(
        operation="execute",
        package_id="browser.service",
        package_version=2,
        package_digest="04d3f1dfb4e48c86688438229d90d3fcc3751589bee16c5e605d31b9e504c80b",
        handler_ref=handler_ref,
        host_operation=BROWSER_SERVICE_HOST_OPERATION,
        attempt_ref="attempt-browser-1",
        idempotency_key="browser-idempotency-1",
        effect_receipt_ref="effect-browser-1",
        arguments={"intent": "structured_reading"},
        execution_id="execution-browser-1",
        generation=1,
        step_id="step-browser-1",
        controller_request_sha256="a" * 64,
        timeout_ms=120_000,
    )


def _control(request):
    return ToolExecutionControl(
        execution_id=request.execution_id,
        generation=request.generation,
        step_id=request.step_id,
        attempt_ref=request.attempt_ref,
        request_sha256=request.controller_request_sha256,
        deadline_monotonic_ns=10_000_000_000,
        cancellation=_NeverCancelled(),
        _monotonic_ns=lambda: 1,
        current_owner_epoch=request.current_owner_epoch,
    )


def _conversation_descriptor(handler):
    declaration = browser_service_managed_package_declaration(Path(__file__).resolve().parents[3])
    return next(item for item in ToolPackageDescriptorAdapter().adapt(
        declaration.manifest, declaration.binding.descriptor_binding(),
    ) if item.origin.package_handler_ref == handler)


def _conversation_attempt(handler="browser_service.acquire", **changes):
    values = _request(handler).model_dump(mode="python", exclude={"request_sha256"})
    values.update(execution_id="interactive-" + "a" * 32, effect_receipt_ref=None,
                  current_owner_epoch="tool-owner-test")
    values.update(changes)
    return GenericPackageTransportRequest.create(**values)


def _conversation_turn(request):
    descriptor = _conversation_descriptor(request.handler_ref)
    binding = InteractiveBinding(
        "principal", "0" * 32, "1" * 32, "agent", 2,
        lambda *_: False, (), (descriptor.descriptor_ref,), lambda _: (),
        lambda _: None, lambda *_: 0, lambda *_: None,
    )
    return (
        SimpleNamespace(binding=binding, spec=SimpleNamespace(execution_id=request.execution_id)),
        SimpleNamespace(descriptor_ref=descriptor.descriptor_ref, arguments=request.arguments),
    )


def _scoped_browser_authority(binding):
    return {
        "owner_person_id": "owner", "subject_id": binding.subject_id,
        "workspace_id": "workspace", "identity_epoch": "native-login",
        "project_id": binding.project_id, "conversation_id": binding.conversation_id,
        "owner_epoch": binding.owner_epoch,
    }


def test_conversation_browser_acquire_declaration_matches_the_personal_policy():
    acquire = _conversation_descriptor("browser_service.acquire")
    codec = InteractiveCodec((acquire,), native=True, responses=False, structured=False)
    _, parameters = codec.start()
    [tool] = parameters["tools"]
    function = tool["function"]
    assert function["parameters"]["properties"]["intent"]["enum"] == ["structured_reading", "visual_verification"]
    assert "local HTML" in function["description"]
    acquire.validate_arguments({"intent": "managed_recipe"})

    def decode(intent):
        return codec.decode({"text": "", "tool_calls": [{"id": "call-1", "type": "function", "function": {
            "name": function["name"], "arguments": json.dumps({"intent": intent}),
        }}]})

    with pytest.raises(_ToolArgumentsRejected):
        decode("managed_recipe")
    assert decode("visual_verification").tool.arguments == {"intent": "visual_verification"}


def test_conversation_browser_uses_only_the_published_capability_subset():
    acquire = _conversation_descriptor("browser_service.acquire")
    action = _conversation_descriptor("browser_service.act")
    open_page = _conversation_descriptor("browser_service.open")
    assert conversation_browser_descriptor(acquire)
    assert conversation_browser_descriptor(action)
    assert not conversation_browser_descriptor(_conversation_descriptor("browser_service.extract"))
    assert conversation_browser_policy(acquire.descriptor_ref, {"intent": "visual_verification"}).disposition == "covered"
    assert conversation_browser_policy(acquire.descriptor_ref, {"intent": "managed_recipe"}).disposition == "denied"
    assert conversation_browser_policy(acquire.descriptor_ref, {
        "intent": "structured_reading", "conversation_id": "somebody-else",
    }).disposition == "denied"
    assert conversation_browser_policy(open_page.descriptor_ref, {
        "destination": "https://user:secret@example.com/",
    }).disposition == "denied"
    decision = conversation_browser_policy(open_page.descriptor_ref, {
        "destination": "https://example.com/?secret=must-not-enter-preview",
    })
    assert decision.disposition == "approvable"
    assert decision.preview["destination_host"] == "example.com"
    assert "secret" not in str(decision.preview)
    decision = conversation_browser_policy(action.descriptor_ref, {
        "action": {"kind": "type", "text": "secret"},
    })
    assert decision.disposition == "approvable" and not decision.requires_human_approval
    assert decision.preview["text_characters"] == 6 and "secret" not in str(decision.preview)


def test_conversation_browser_exact_live_binding_not_a_task_or_model_argument():
    request = _conversation_attempt()
    turn, call = _conversation_turn(request)
    gateway = _Gateway()
    checked = []
    transport = SidecarBrowserServiceTransport(
        gateway, interactive_scope=lambda binding: checked.append(binding) or _scoped_browser_authority(binding),
        execution_binding=lambda _: pytest.fail("conversation must not ask for Task authority"),
        beichen_execution_binding=lambda _: pytest.fail("conversation must not ask for Beichen authority"),
    )
    observe = _conversation_attempt(operation="reconcile", arguments={})
    assert transport.invoke(observe, control=_control(observe)) is None

    def physical(_, __, *, record, authorize_dispatch):
        with pytest.raises(GenericPackageHostError, match="dispatch does not match"):
            transport.invoke(request, control=_control(request))
        assert authorize_dispatch()
        assert not authorize_dispatch()
        wrong = _conversation_attempt(arguments={"intent": "visual_verification"})
        with pytest.raises(GenericPackageHostError, match="dispatch does not match"):
            transport.invoke(wrong, control=_control(wrong))
        foreign = _conversation_attempt(execution_id="interactive-" + "b" * 32)
        with pytest.raises(GenericPackageHostError, match="authority unavailable"):
            transport.invoke(foreign, control=_control(foreign))
        return transport.invoke(request, control=_control(request))

    result = run_conversation_browser_effect(physical, turn, call, record=None, authorize_dispatch=lambda: True)
    assert result.result.status == "succeeded"
    assert checked == [turn.binding]
    [dispatched] = gateway.calls
    assert dispatched["parent_request_id"] == CONVERSATION_BROWSER_HOST_ROUTE
    assert dispatched["payload"] == {
        "kind": "attempt", "request": request.model_dump(mode="json"),
        "conversation_scope": _scoped_browser_authority(turn.binding),
    }
    with pytest.raises(GenericPackageHostError, match="dispatch does not match"):
        transport.invoke(request, control=_control(request))
    wrong = _conversation_attempt(operation="reconcile", arguments={}, current_owner_epoch="foreign")
    with pytest.raises(GenericPackageHostError, match="another Attempt"):
        transport.invoke(wrong, control=_control(wrong))
    assert transport.invoke(observe, control=_control(observe)).result.status == "succeeded"
    assert [wire["payload"]["request"]["operation"] for wire in gateway.calls] == ["execute", "reconcile"]


def test_lost_conversation_browser_reply_can_only_observe_not_replay():
    request = _conversation_attempt()
    turn, call = _conversation_turn(request)

    class LostReply(_Gateway):
        def request(self, **wire):
            result = super().request(**wire)
            if wire["payload"]["request"]["operation"] == "execute":
                raise SidecarHostGatewayError("test.lost_native_reply")
            return result

    gateway = LostReply()
    live = [True]

    def scope(binding):
        assert binding is turn.binding
        if not live[0]:
            raise GenericPackageHostError("revoked")
        return _scoped_browser_authority(binding)

    transport = SidecarBrowserServiceTransport(gateway, interactive_scope=scope)

    def physical(_, __, *, record, authorize_dispatch):
        assert authorize_dispatch()
        return transport.invoke(request, control=_control(request))

    with pytest.raises(GenericPackageHostError, match="lost_native_reply"):
        run_conversation_browser_effect(physical, turn, call, record=None, authorize_dispatch=lambda: True)
    with pytest.raises(GenericPackageHostError, match="cannot replay"):
        run_conversation_browser_effect(physical, turn, call, record=None, authorize_dispatch=lambda: True)
    observe = _conversation_attempt(operation="reconcile", arguments={})
    live[0] = False
    with pytest.raises(GenericPackageHostError, match="revoked"):
        transport.invoke(observe, control=_control(observe))
    live[0] = True
    assert transport.invoke(observe, control=_control(observe)).result.status == "succeeded"
    assert [wire["payload"]["request"]["operation"] for wire in gateway.calls] == ["execute", "reconcile"]


def test_scoped_preflight_denial_proves_no_dispatch_after_lost_reply():
    request = _conversation_attempt()
    turn, call = _conversation_turn(request)

    class PreflightGateway(_Gateway):
        def request(self, **wire):
            self.calls.append(wire)
            if ("conversation_scope" in wire["payload"]
                    and wire["payload"]["request"]["operation"] == "execute"):
                raise SidecarHostGatewayError("test.lost_native_reply")
            return {"state": "rejected_before_dispatch", "attachments": [], "response": {
                "outcome": {"status": "failed", "error": {
                    "code": "browser_service.tool_arguments_invalid", "retryable": False,
                }},
            }}

    gateway = PreflightGateway()
    transport = SidecarBrowserServiceTransport(gateway, interactive_scope=_scoped_browser_authority)

    def physical(_, __, *, record, authorize_dispatch):
        assert authorize_dispatch()
        return transport.invoke(request, control=_control(request))

    with pytest.raises(GenericPackageHostError, match="lost_native_reply"):
        run_conversation_browser_effect(physical, turn, call, record=None, authorize_dispatch=lambda: True)
    observe = _conversation_attempt(operation="reconcile", arguments={})
    response = transport.invoke(observe, control=_control(observe))
    assert response is not None
    result = response.result
    assert (result.status, result.executed, result.effect, result.outcome_known) == ("failed", False, False, True)
    assert result.cumulative_usage.tool_cost_units.value == 0
    assert result.error.code == "browser_service.tool_arguments_invalid"
    assert [wire["payload"]["request"]["operation"] for wire in gateway.calls] == ["execute", "reconcile"]

    # The ordinary task route cannot supply this conversation-only proof.
    unscoped = _request()
    with pytest.raises(GenericPackageHostError, match="invalid attempt state"):
        transport.invoke(unscoped, control=_control(unscoped))


def test_conversation_capture_checks_scope_again_for_the_canonical_artifact_chunk():
    capture = _conversation_attempt("browser_service.capture", arguments={
        "lease": {"lease_ref": "lease", "generation": 1},
        "page": {"page_ref": "page", "generation": 1},
        "area": {"kind": "viewport"},
    })
    turn, call = _conversation_turn(capture)
    artifact = b"isolated transport attachment fixture"
    digest = sha256(artifact).hexdigest()

    class CaptureGateway(_Gateway):
        def request(self, **wire):
            self.calls.append(wire)
            if wire["payload"]["kind"] == "attachment_chunk":
                return {"data_base64": b64encode(artifact).decode("ascii")}
            return {"state": "completed", "response": self.response, "attachments": [{
                "attachment_ref": "capture-artifact", "media_type": "image/png",
                "sha256": digest, "size_bytes": len(artifact),
            }]}

    gateway = CaptureGateway()
    checked = []
    transport = SidecarBrowserServiceTransport(
        gateway, interactive_scope=lambda binding: checked.append(binding) or _scoped_browser_authority(binding),
    )

    def physical(_, __, *, record, authorize_dispatch):
        assert authorize_dispatch()
        return transport.invoke(capture, control=_control(capture))

    result = run_conversation_browser_effect(physical, turn, call, record=None, authorize_dispatch=lambda: True)
    assert result.attachments[0].sha256 == digest and result.attachments[0].data == artifact
    assert checked == [turn.binding, turn.binding]
    assert [wire["payload"]["kind"] for wire in gateway.calls] == ["attempt", "attachment_chunk"]
    assert all(wire["parent_request_id"] == CONVERSATION_BROWSER_HOST_ROUTE
               and wire["payload"]["conversation_scope"] == _scoped_browser_authority(turn.binding)
               for wire in gateway.calls)


@pytest.mark.parametrize(
    ("handler", "preflight_denied"), [
        ("browser_service.acquire", False), ("browser_service.capture", False),
        ("browser_service.open", False), ("browser_service.acquire", True),
    ],
    ids=["acquire", "capture_png_followup", "open_quota_reached", "native_preflight_denied"],
)
def test_model_uses_the_current_tool_gateway_for_its_conversation_browser(tmp_path, handler, preflight_denied):
    # Real provider codec, scheduler, Attempt and package host. Only the
    # external provider and the desktop pipe endpoints are local fixtures.
    capture = handler == "browser_service.capture"
    quota = handler == "browser_service.open"
    browser_ref = _conversation_descriptor(handler).descriptor_ref
    lease = {"lease_ref": "test-lease", "generation": 1}
    if capture:
        arguments = {"lease": lease, "page": {"page_ref": "test-page", "generation": 1},
                     "area": {"kind": "viewport"}}
    elif quota:
        arguments = {"lease": lease, "destination": "https://example.com/"}
    else:
        arguments = {"intent": "structured_reading"}
    model_receipts = []
    model_png = []
    png = b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aZ1cAAAAASUVORK5CYII=")
    digest = sha256(png).hexdigest()

    class BrowserPipe(_Gateway):
        capture_attempts = 0

        def request(self, **wire):
            payload = wire["payload"]
            if payload["kind"] == "sequence_visibility":
                return {"state": "current", "availability_revision": 7}
            result = super().request(**wire)
            if preflight_denied:
                result["state"] = "rejected_before_dispatch"
            if not capture:
                return result
            if payload["kind"] == "attachment_chunk":
                assert payload["offset"] == 0 and payload["length"] == len(png)
                return {"data_base64": b64encode(png).decode("ascii")}
            if payload["kind"] == "ack":
                [commit] = payload["ack"]["commits"]
                assert commit["source_sha256"] == digest and commit["read_back_verified"] is True
                return {"acknowledged": True}
            assert payload["kind"] == "attempt"
            self.capture_attempts += 1
            if self.capture_attempts == 1:
                result["attachments"] = [{"attachment_ref": "captured-png", "media_type": "image/png",
                                          "sha256": digest, "size_bytes": len(png)}]
            else:
                result["response"] = _browser_response(disposition="automation_prohibited")
            return result

    gateway = BrowserPipe(response={"outcome": {"status": "failed", "error": {
        "code": "browser_service.chat_quota_reached",
        "message_key": "error.browser_service.chat_quota_reached",
        "retryability": "after_condition",
        "safe_params": {"receipt_ref": "browser-receipt-quota-test"},
    }}} if quota else {"outcome": {"status": "failed", "error": {
        "code": "browser_service.tool_arguments_invalid", "retryable": False,
    }}} if preflight_denied else None)

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            last = wire["messages"][-1]
            images = [part["image_url"]["url"] for item in wire["messages"]
                      if isinstance(item.get("content"), list) for part in item["content"]
                      if part.get("type") == "image_url"]
            if images:
                # The image is resolved by the real provider adapter from the
                # controller's committed artifact, not supplied by tool JSON.
                assert capture and not model_png and last["role"] == "user"
                [data_uri] = images
                assert data_uri.startswith("data:image/png;base64,")
                model_png.append(b64decode(data_uri.split(",", 1)[1], validate=True))
                model_receipts.append(json.loads(wire["messages"][-2]["content"]))
                message, finish = self.tool_proposal(wire, "second-browser-attempt")
            elif last["role"] == "tool":
                model_receipts.append(json.loads(last["content"]))
                message = {"content": "Browser result received"}
                finish = "stop"
            else:
                message, finish = self.tool_proposal(wire, "first-browser-attempt")
            body = json.dumps({"choices": [{"message": message, "finish_reason": finish}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def tool_proposal(self, wire, call_id):
            [tool] = wire["tools"]
            function = tool["function"]
            assert set(function["parameters"]["properties"]) == set(arguments)
            return ({"content": "", "tool_calls": [{
                "id": call_id, "type": "function", "function": {
                    "name": function["name"], "arguments": json.dumps(arguments),
                },
            }]}, "tool_calls")

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, *_ = _runtime(tmp_path, configured=False)
    runtime._host_gateway = gateway
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def framework_factory(*, roots, model_options, tool_options):
        actor = FrameworkActor("principal", "workspace", core_admin=True)
        owner = ConversationFramework(
            roots.data_root.parent / "browser-test-framework", resolve_actor=lambda: actor,
            model_options=model_options, tool_options=lambda: tuple(ref for ref in tool_options() if ref == browser_ref),
            policy_capability=lambda actor, scope, ref, args: conversation_browser_policy(ref, args),
        )

        def native_scope(binding):
            assert owner.validate_binding(binding)
            return _scoped_browser_authority(binding)

        owner.native_browser_scope = native_scope
        return owner

    runtime._interactive_framework_factory = framework_factory

    def call(operation, payload):
        response = _call(runtime, operation, payload)
        assert response.failure is None, (operation, response.failure)
        return response.completed

    try:
        runtime.start()
        control = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        catalog = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="test-scoped-browser-model")
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="test-loopback-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        assert "vision_input" not in setup["mutation"]["channel"]["models"][0]["capabilities"]
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "scoped-browser-test-model",
            "expected_settings_revision": control["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model}})["disposition"] == "applied"
        assert browser_ref in runtime._interactive_tool_refs()
        session = call("conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "title": "Browser owner", "permission_mode": "full", "project_id": None,
        })["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        turn = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "Acquire a lease"})
        deadline = monotonic() + 12
        cursor = 0
        terminal = None
        while terminal is None and monotonic() < deadline:
            page = call("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            terminal = next((event["payload"] for event in page["events"] if event["kind"] == "turn.state"
                and event["payload"].get("turn_id") == turn["turn_id"]
                and event["payload"]["state"] in {"completed", "failed", "interrupted", "unknown"}), None)
        assert terminal is not None and terminal["state"] == "completed", terminal
        if capture:
            assert model_png == [png]
            assert len(model_receipts) == 2 and model_receipts[-1]["error"]["code"] == "browser_service.automation_prohibited"
            assert [wire["payload"]["kind"] for wire in gateway.calls] == ["attempt", "attachment_chunk", "ack", "attempt"]
        else:
            [tool_receipt] = model_receipts
            assert tool_receipt["result"] == gateway.response
            assert [wire["payload"]["kind"] for wire in gateway.calls] == ["attempt"]
            if preflight_denied:
                assert tool_receipt["disposition"] == "not_executed"
                assert tool_receipt["executed"] is False and tool_receipt["outcome_known"] is True
                assert tool_receipt["error"]["code"] == "browser_service.tool_arguments_invalid"
            if quota:
                assert tool_receipt["status"] == "failed"
                assert tool_receipt["disposition"] == "executed_no_effect"
                assert tool_receipt["outcome_known"] is True and tool_receipt["effect"] is False
                error = tool_receipt["error"]
                assert error["code"] == "browser_service.chat_quota_reached"
                assert error["retryable"] is False
                assert "No new tab was opened and no existing tab was closed" in error["message"]
                assert "your own lease" in error["message"] and "ask the user" in error["message"]
        for sent in gateway.calls:
            assert sent["parent_request_id"] == CONVERSATION_BROWSER_HOST_ROUTE
            assert all(sent["payload"]["conversation_scope"][key] == value for key, value in scope.items())
            if sent["payload"]["kind"] == "attempt":
                attempt = sent["payload"]["request"]
                assert attempt["handler_ref"] == handler and attempt["operation"] == "execute"
                assert attempt["execution_id"] == "interactive-" + turn["turn_id"]
                assert sent["payload"]["sequence_visibility_revision"] == 7
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)
    assert runtime.terminal_zero_active


@pytest.mark.parametrize(("mode", "receipt"), [("workbench", "terminal"), ("design", "late"), ("workbench", "known")])
def test_private_sidebar_click_reads_one_original_attempt_then_requires_explicit_continue(tmp_path, monkeypatch, mode, receipt):
    import httpx

    from core.conversation_framework.native_host import NATIVE_INVOKE
    from core.yichen_llm_workbench.v2.agent_runtime.browser_click import BROWSER_CLICK_OUTCOME_UNKNOWN
    from core.yichen_llm_workbench.v2.agent_runtime.context import _EXCHANGE_PREFIX
    from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeAttemptStatus
    from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
    from .test_interactive_codex_ledger import _until_terminal

    click_ref = _conversation_descriptor("browser_service.act").descriptor_ref
    page = {"page_ref": "test-page", "generation": 1}
    arguments = {"lease": {"lease_ref": "test-lease", "generation": 1}, "page": page, "action": {
        "kind": "click", "element": {"element_ref": "target-button", "page": page, "document_generation": 1,
                                     "expires_at_unix_ms": 2_000_000_000_000}}}
    model_inputs, attempts = [], []
    progress = {"outcome": {"status": "failed", "error": {
        "code": "browser_service.operation_in_progress", "retryability": "after_condition"}}}
    completed_unknown = _browser_response(disposition="outcome_unknown")
    original_text, successor_text, queued_text = "Click fixture button once.", "Continue without the old click.", "Queued follow-up."

    def provider(request):
        wire = json.loads(request.content)
        model_inputs.append(wire["messages"])
        last = wire["messages"][-1]
        message, reason = {"content": "Done."}, "stop"
        if last == {"role": "user", "content": original_text}:
            name = "wb_" + sha256(click_ref.encode()).hexdigest()[:32]
            assert any(tool["function"]["name"] == name for tool in wire["tools"])
            message, reason = {"content": "", "tool_calls": [{"type": "function", "id": "one-exact-click",
                "function": {"name": name, "arguments": json.dumps(arguments)}}]}, "tool_calls"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}})

    def gateway(*, parent_request_id, operation, payload, timeout_seconds):
        if parent_request_id != CONVERSATION_BROWSER_HOST_ROUTE:
            return {"state": "unavailable"}
        assert operation == BROWSER_SERVICE_HOST_OPERATION
        if payload["kind"] == "sequence_visibility":
            if payload.get("kind_group") != "engineering":
                return {"state": "current", "availability_revision": 2}
            return {"state": "unavailable"}
        if payload["kind"] == "release_execution":
            return {"state": "released"}
        assert payload["kind"] == "attempt"
        assert all(payload["conversation_scope"][key] == value for key, value in scope.items())
        attempt = payload["request"]
        attempts.append(attempt)
        assert attempt["handler_ref"] == "browser_service.act"
        if attempt["operation"] == "execute":
            assert attempt["arguments"] == arguments and len(attempts) == 1
            response = completed_unknown if receipt == "terminal" else progress
        else:
            assert attempt["operation"] == "reconcile" and not attempt["arguments"]
            for key in ("execution_id", "current_owner_epoch", "attempt_ref", "idempotency_key", "controller_request_sha256"):
                assert attempt[key] == attempts[0][key]
            if receipt == "late" and len(attempts) == 2:
                response = progress
            elif receipt == "late" and len(attempts) == 3:
                return {"state": "absent"}
            else:
                response = _browser_response() if receipt == "known" else completed_unknown
        return {"state": "completed", "response": response, "attachments": []}

    with current_kernel_fixture(tmp_path, monkeypatch, provider, sidecar_facade=True) as host:
        monkeypatch.setattr(host.sidecar._host_gateway, "request", gateway)
        identity = {"owner_person_id": "local-person", "subject_id": "click-fixture", "workspace_id": "fixture",
                    "identity_epoch": "fixture-session"}

        def call(operation, body):
            response = _call(host.sidecar, operation, body)
            assert response.failure is None, (operation, response.failure)
            return response.completed

        setup = _put_provider_payload(key="click-fixture-model")
        setup["expected_revision"] = call("llm.management.providers.snapshot", {"schema_version": "2.0",
            "operation": "llm.management.providers.snapshot"})["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0, credential_value="click-fixture-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url="https://example.invalid/v1", auth_kind="bearer",
            options={"api_variant": "openai_chat_completions", "context_window_tokens": 32_768})
        apply_fixture_channel(host.sidecar, setup)
        controls = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": controls["settings"]["settings_revision"],
            "caller_idempotency_key": "click-fixture-model",
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})["disposition"] == "applied"

        def native(operation, body, *, failure=None):
            response = _call(host.sidecar, NATIVE_INVOKE, {**identity, "operation": operation, "payload": body})
            if failure is not None:
                assert response.failure == (failure, False)
            else:
                assert response.failure is None, (operation, response.failure)
                return response.completed

        if mode == "design":
            row = native("conversation.framework.design.create", {"mutation_id": uuid4().hex,
                "title": "Private design click fixture"})["entry"]["session"]
        else:
            row = native("conversation.framework.session.create", {"mutation_id": uuid4().hex, "project_id": None,
                "permission_mode": "user_approval", "title": "Private workbench click fixture"})["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

        def interactive(operation, *, failure=None, **body):
            return native("llm.interactive." + operation, {**scope, **body}, failure=failure)

        def submit(operation, content):
            return interactive(operation, request_id=uuid4().hex, text=content)

        request_id = uuid4().hex
        started = interactive("turn.start", text=original_text, request_id=request_id)
        history = _until_terminal(native, scope, started["turn_id"], "waiting_approval")
        approval, = [event["payload"] for event in history if event["kind"] == "approval.requested"]
        parked, = host.kernel._interactive_runtime._agents.values()
        assert not attempts
        queued = None if receipt == "known" else submit("turn.queue", queued_text)
        native("conversation.framework.approval.resolve", {**scope, "decision": "approve", **{
            key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")}})
        state = "completed" if receipt == "known" else "unknown"
        history = _until_terminal(native, scope, started["turn_id"], state)
        parked.future.result(timeout=5)
        assert [attempt["operation"] for attempt in attempts] == ["execute", "reconcile"]
        if receipt == "known":
            assert len(model_inputs) == 2 and json.loads(model_inputs[-1][-1]["content"])["outcome_known"] is True
            assert parked.retired
            return

        terminal, = [e["payload"] for e in history if e["kind"] == "turn.state" and e["payload"]["state"] == "unknown"]
        assert terminal["code"] == (BROWSER_CLICK_OUTCOME_UNKNOWN if receipt == "terminal" else "llm.interactive.outcome_unknown")
        paused = interactive("queue.list")
        assert paused["paused"] and [entry["entry_id"] for entry in paused["entries"]] == [queued["entry_id"]]
        assert interactive("turn.start", text=original_text, request_id=request_id) == started
        assert len(attempts) == 2 and len(model_inputs) == 1
        original_attempt = parked.owner.attempt(parked.browser_click.token)
        assert original_attempt.status is RuntimeAttemptStatus.UNKNOWN and not parked.retired
        before = parked.owner.snapshot().budget

        if receipt == "late":
            interactive("turn.start", text="An unsent draft", request_id=uuid4().hex,
                        failure="llm.interactive.outcome_unknown")
            assert len(attempts) == 3 and len(model_inputs) == 1 and interactive("queue.list") == paused
        else:
            new = submit("turn.start", successor_text)
            _until_terminal(native, scope, new["turn_id"], "completed")
            assert interactive("queue.list") == paused
            assert model_inputs[-1][-1]["content"] == successor_text

        interactive("queue.start", request_id=uuid4().hex, expected_revision=paused["revision"], entry_id=queued["entry_id"])
        history = _until_terminal(native, scope, queued["turn_id"], "completed")
        assert model_inputs[-1][-1]["content"] == queued_text
        assert len(model_inputs) == (2 if receipt == "late" else 3)
        assert all("An unsent draft" not in json.dumps(messages) for messages in model_inputs)
        prior_outputs = [json.loads(m["content"].removeprefix(_EXCHANGE_PREFIX))["result"]
                         for m in model_inputs[-1] if m["content"].startswith(_EXCHANGE_PREFIX)]
        old, = prior_outputs
        assert old["outcome_known"] is False and old["status"] == "outcome_unknown"
        assert parked.owner.snapshot().budget == before and parked.owner.attempt(parked.browser_click.token) == original_attempt
        assert parked.browser_click.delivery_closed and interactive("queue.list")["entries"] == []
        assert [attempt["operation"] for attempt in attempts] == ["execute"] + ["reconcile"] * (3 if receipt == "late" else 1)
        assert sum(e["kind"] == "turn.state" and e["payload"]["turn_id"] == started["turn_id"]
                   and e["payload"]["state"] == "unknown" for e in history) == 1


def test_sidebar_recovery_does_not_match_other_browser_actions():
    from core.yichen_llm_workbench.v2.agent_runtime.browser_click import is_sidebar_click

    act = _conversation_descriptor("browser_service.act").descriptor_ref
    assert is_sidebar_click(act, {"action": {"kind": "click"}})
    assert not is_sidebar_click(act, {"action": {"kind": "click_point"}})
    assert not is_sidebar_click(_conversation_descriptor("browser_service.open").descriptor_ref, {"action": {"kind": "click"}})


def test_sidecar_browser_transport_uses_the_single_authenticated_host_route():
    gateway = _Gateway()
    request = _request()

    response = SidecarBrowserServiceTransport(gateway).invoke(
        request,
        control=_control(request),
    )

    assert response is not None
    assert response.result.status == "succeeded"
    assert response.result.disposition == "applied"
    assert response.result.attempt_ref == request.attempt_ref
    assert response.result.receipt_ref == "browser-receipt-transport-test"
    assert response.result.effect is True
    assert response.result.measurement_provenance[0].authority_ref == "host:browser.service.standard-tool.v2"
    assert response.attachments == ()
    assert gateway.calls[0]["parent_request_id"] == BROWSER_SERVICE_HOST_ROUTE
    assert gateway.calls[0]["operation"] == BROWSER_SERVICE_HOST_OPERATION
    assert gateway.calls[0]["payload"] == {
        "kind": "attempt",
        "request": request.model_dump(mode="json"),
    }


@pytest.mark.parametrize("trusted_beichen", [True, False])
def test_controlled_browser_classification_only_uses_trusted_task_binding(trusted_beichen):
    gateway = _Gateway()
    values = _request().model_dump(mode="python", exclude={"request_sha256"})
    values["arguments"] = {"beichen_controlled": not trusted_beichen, "intent": "structured_reading"}
    request = GenericPackageTransportRequest.create(**values)
    seen = []
    transport = SidecarBrowserServiceTransport(
        gateway,
        beichen_execution_binding=lambda execution_id: seen.append(execution_id) or trusted_beichen,
    )
    transport.invoke(request, control=_control(request))
    assert seen == [request.execution_id]
    assert gateway.calls[0]["payload"]["beichen_controlled"] is trusted_beichen
    assert gateway.calls[0]["payload"]["request"]["arguments"]["beichen_controlled"] is not trusted_beichen


def test_invalid_trusted_browser_binding_fails_before_host_dispatch():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(gateway, beichen_execution_binding=lambda _: "true")
    with pytest.raises(GenericPackageHostError, match="trusted task binding"):
        transport.invoke(request, control=_control(request))
    assert gateway.calls == []


def test_beichen_target_receipt_uses_its_declared_authority_not_browser_authority():
    from core.yichen_llm_workbench.v2.managed_package_declarations import beichen_target_managed_package_declaration

    declaration = beichen_target_managed_package_declaration(Path(__file__).resolve().parents[3])
    values = _request("beichen_target.read").model_dump(mode="python", exclude={"request_sha256"})
    values.update(package_id=declaration.manifest.package_id,
                  package_version=declaration.manifest.package_version,
                  package_digest=declaration.manifest.package_digest,
                  arguments={"target_ref": "target:test", "offset": 0, "max_bytes": 4096})
    request = GenericPackageTransportRequest.create(**values)
    response = SidecarBrowserServiceTransport(_Gateway()).invoke(request, control=_control(request))
    assert response.result.measurement_provenance[0].authority_ref == declaration.binding.host_authority_ref
    assert response.result.effect is False


def test_sidecar_transport_attaches_trusted_task_binding_to_host_attempt():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        execution_binding=lambda execution_id: (
            f"public-{execution_id}",
            "beichen-task:local-1",
        ),
    )

    transport.invoke(request, control=_control(request))

    assert gateway.calls[0]["payload"]["public_execution_ref"] == (
        "public-execution-browser-1"
    )
    assert gateway.calls[0]["payload"]["external_task_ref"] == (
        "beichen-task:local-1"
    )


def test_sidecar_browser_transport_releases_the_terminal_execution_owner():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        public_execution_ref=lambda execution_id: f"public-{execution_id}",
    )

    transport.invoke(request, control=_control(request))

    assert transport.release_public_execution("public-execution-browser-1") is True
    assert gateway.calls[-1]["payload"] == {
        "kind": "release_execution",
        "execution_id": "execution-browser-1",
    }
    assert transport.release_public_execution("public-execution-browser-1") is False


def test_failed_terminal_cleanup_keeps_the_owner_mapping_for_retry():
    gateway = _Gateway(fail_release_once=True)
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        public_execution_ref=lambda execution_id: f"public-{execution_id}",
    )
    transport.invoke(request, control=_control(request))

    with pytest.raises(GenericPackageHostError, match="surface_cleanup_required"):
        transport.release_public_execution("public-execution-browser-1")

    assert transport.release_public_execution("public-execution-browser-1") is True


@pytest.mark.parametrize(
    (
        "domain_disposition",
        "handler_ref",
        "expected_status",
        "expected_effect",
        "expected_error_code",
    ),
    (
        ("succeeded", "browser_service.acquire", "succeeded", True, None),
        ("succeeded", "browser_service.observe", "succeeded", False, None),
        ("succeeded", "browser_service.extract", "succeeded", True, None),
        (
            "user_authorization_required",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.user_authorization_required",
        ),
        (
            "site_policy_denied",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.site_policy_denied",
        ),
        (
            "recipe_not_configured",
            "browser_service.extract",
            "failed",
            False,
            "browser_service.recipe_not_configured",
        ),
        (
            "financial_policy_denied",
            "browser_service.open",
            "failed",
            False,
            "browser_service.financial_policy_denied",
        ),
        (
            "timed_out",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.timed_out",
        ),
        (
            "failed",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.failed",
        ),
        ("cancelled", "browser_service.acquire", "cancelled", False, None),
    ),
)
def test_browser_typed_domain_disposition_controls_terminal_outcome(
    domain_disposition,
    handler_ref,
    expected_status,
    expected_effect,
    expected_error_code,
):
    request = _request(handler_ref)
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition=domain_disposition))
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == expected_status
    assert result.disposition == (
        "applied" if domain_disposition == "succeeded" else domain_disposition
    )
    assert result.executed is True
    assert result.effect is expected_effect
    assert result.outcome_known is True
    assert result.receipt_ref == "browser-receipt-transport-test"
    if expected_error_code is None:
        assert result.error is None
    else:
        assert result.error is not None
        assert result.error.code == expected_error_code
        assert result.error.cause_ref == "browser-receipt-transport-test"


@pytest.mark.parametrize("disposition", ("user_authorization_required", "site_policy_denied"))
def test_browser_site_refusal_reports_the_real_layer_without_url_secrets(disposition):
    values = _request("browser_service.open").model_dump(
        mode="python", exclude={"request_sha256"}
    )
    values["arguments"] = {
        "lease": {"lease_ref": "lease-test", "generation": 1},
        "destination": "https://Example.com:443/private?token=secret#authorization",
    }
    request = GenericPackageTransportRequest.create(**values)
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition=disposition))
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "site_policy"
    assert error.details["requested_origin"] == "https://example.com"
    assert error.details["suggested_actions"] == ["browser.service.site_policy_settings"]
    assert "popup is pending" in error.message or "do not repeat" in error.message
    assert "secret" not in str(error.model_dump())


def test_browser_missing_recipe_is_not_misreported_as_site_permission():
    request = _request("browser_service.extract")
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="recipe_not_configured"))
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.code == "browser_service.recipe_not_configured"
    assert error.details["authorization_layer"] == "managed_recipe_configuration"
    assert error.details["suggested_actions"] == ["browser.service.browser_observe"]
    assert error.retryable is False
    assert "Do not invent" in error.message


def test_browser_financial_refusal_is_a_hard_policy_not_a_site_approval():
    request = _request("browser_service.open")
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="financial_policy_denied"))
    ).invoke(request, control=_control(request))
    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "financial_hard_policy"
    assert error.details["suggested_actions"] == ["browser.service.choose_nonfinancial_destination"]
    assert error.retryable is False
    assert "cannot override" in error.message


def test_browser_mode_refusal_keeps_host_evidence_and_does_not_request_site_authorization():
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(response={
            "outcome": {
                "status": "failed",
                "error": {
                    "code": "browser_service.tool_user_authorization_required",
                    "message_key": "error.browser_service.tool_user_authorization_required",
                    "retryability": "manual",
                    "safe_params": {"scope": "personal"},
                },
            },
        })
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "personal_browser_availability"
    assert error.details["host_safe_params"] == {"scope": "personal"}
    assert error.details["suggested_actions"] == ["browser.service.personal_browser_settings"]


def test_browser_typed_outcome_unknown_preserves_receipt_ownership():
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="outcome_unknown"))
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == "outcome_unknown"
    assert result.disposition == "outcome_unknown"
    assert result.executed is None
    assert result.effect is None
    assert result.effect_ref is None
    assert result.outcome_known is False
    assert result.receipt_ref == "browser-receipt-transport-test"
    assert result.responsibility_receipt_ref == result.receipt_ref
    assert result.measurement_responsibility_receipt_ref == result.receipt_ref
    assert result.cumulative_usage.unknown_dimensions()
    assert result.retryable is True
    assert result.retry_after_unix_ms == result.completed_at_unix_ms + 1_000
    assert result.error is not None
    assert result.error.code == "browser_service.outcome_unknown"
    assert result.error.cause_ref == result.receipt_ref


@pytest.mark.parametrize("code", [
    "browser_service.operation_in_progress", "browser_service.previous_attempt_outcome_unknown",
])
def test_unsettled_browser_outer_failure_requires_readback_and_cannot_be_retried(code):
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(
            response={
                "outcome": {
                    "status": "failed",
                    "error": {
                        "code": code,
                        "retryability": "after_condition",
                    },
                }
            }
        )
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == result.disposition == "outcome_unknown"
    assert result.outcome_known is False
    assert result.executed is result.effect is None
    assert result.responsibility_receipt_ref == result.receipt_ref
    assert result.retryable is False
    assert result.retry_after_unix_ms is None
    assert result.error is not None
    assert result.error.code == code


@pytest.mark.parametrize(
    "response",
    (
        _browser_response(disposition="succeeded", outcome_known=False),
        {
            "outcome": {
                "status": "succeeded",
                "data": {
                    "context": {
                        "disposition": "site_policy_denied",
                        "outcome_known": True,
                    }
                },
            }
        },
    ),
)
def test_browser_typed_domain_context_rejects_malformed_outcomes(response):
    request = _request()

    with pytest.raises(GenericPackageHostError, match="result context is invalid"):
        SidecarBrowserServiceTransport(_Gateway(response=response)).invoke(
            request,
            control=_control(request),
        )
