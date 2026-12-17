from __future__ import annotations

import json
import threading
import time
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest
from PIL import Image

from core.beichen_hub import CapabilityRegistration, ToolCallItem, ToolExecutionStatus
from core.beichen_hub.capabilities.outbound import OutboundMessagingCapabilityProvider
from core.beichen_hub.capture_evidence import VISION_CAPTURE_MODE_METADATA, trusted_desktop_capture_scope
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.contracts import HubRunStatus, LogicalWorkThreadRef
from core.beichen_hub.errors import HUB_CAPABILITY_POLICY_DENIED, HubRuntimeError
from core.beichen_hub.outbound import (
    OUTBOUND_PUBLICATION_UNCERTAIN,
    OutboundMessagingController,
    OutboundRouteRegistry,
)
from core.beichen_hub.run_repository import NATIVE_CONVERSATION_INTERRUPTED
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, _validate_conversation_payload
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.state_store.outbound import OUTBOUND_IDEMPOTENCY_CONFLICT, OUTBOUND_ROUTE_CHANGED
from core.beichen_hub.vision_observer import (
    VISION_OBSERVER_SCOPE_INVALID,
    VISION_OBSERVER_SURFACE_ID,
    vision_observer_context_scope,
    vision_observer_event_scope,
)
from core.llm_core import ChatOutput, TextOutputItem, ToolCall, ToolCallOutputItem

from .test_agent_runner import FakeGateway
from .test_capability_executor import ConfirmationPolicy, FunctionHandler, definition, setup_executor
from .test_outbound_messaging import _service
from .test_sidecar_application import (
    CaptureResponder,
    _TrustedActivityHostGateway,
    _pin_test_primary_chat,
    attachment_payload,
    conversation_request,
    resource_fixture,
)


@pytest.fixture
def observer_request(tmp_path):
    request = replace(conversation_request("native-vision-observer"), operation="conversation.submit")
    path = tmp_path / "observer.png"
    Image.new("RGB", (2, 2)).save(path)
    attachment = {**attachment_payload(path, index=1, media_kind="image"), "mime_type": "image/png"}
    payload = request.payload
    payload.update(
        text="",
        attachments=[],
        context_text="Observation: watch for the blue dot. Use the alert route only.",
        context_attachments=[attachment],
        vision_capture_modes={attachment["attachment_id"]: "vision_only"},
        speech_input=False,
        speech_output=False,
        activity_context={
            "projection": {
                "surface": {"kind": "system_surface", "surface_id": VISION_OBSERVER_SURFACE_ID, "title": "Observation"},
                "fields": [
                    {"key": f"vision_control.observation_{key}", "source": "system", "committed_revision": None,
                     "value": {"type": "integer", "value": offset}}
                    for key, offset in (("start", 13), ("end", 35))
                ],
            },
        },
        beichen_trusted_host_scope={
            "owner_id": payload["actor_id"],
            "principal_id": "principal-01",
            "workspace_id": payload["workspace_id"],
            "desktop_session_id": payload["session_id"],
            "desktop_worker_generation": 1,
            "vision_observer": True,
        },
    )
    return request


def _validate(request, tmp_path):
    return _validate_conversation_payload(
        request.payload, allowed_root=tmp_path, allow_vision_capture_modes=True, allow_vision_observer=True,
    )


def test_observer_requires_its_private_scope_and_preserves_only_read_only_capture(observer_request, tmp_path):
    validated = _validate(observer_request, tmp_path)
    scope = validated["trusted_host_scope"]
    assert scope["vision_observer"] is True
    assert trusted_desktop_capture_scope(scope) is None
    assert validated["context_attachments"][0].metadata[VISION_CAPTURE_MODE_METADATA] == "vision_only"


@pytest.mark.parametrize(("operation", "has_bridge", "has_marker"), [
    ("conversation.submit", False, True), ("conversation.submit", False, False), ("conversation.send", True, True),
])
def test_unmanaged_or_legacy_conversation_cannot_mint_scope(observer_request, tmp_path, operation, has_bridge, has_marker):
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace()
    sidecar.adapter = SimpleNamespace()
    sidecar.conversation_history = None
    sidecar.roots = SimpleNamespace(data_root=tmp_path)
    ended = []
    sidecar.yichen_bridge = SimpleNamespace(end=ended.append) if has_bridge else None
    responder = CaptureResponder()
    if not has_marker:
        del observer_request.payload["beichen_trusted_host_scope"]

    sidecar._handle_conversation(replace(observer_request, operation=operation), responder, threading.Event())

    assert responder.failure == ("beichen.conversation_host_scope_invalid" if has_marker else VISION_OBSERVER_SCOPE_INVALID, False)
    assert responder.events == []
    assert ended == ([observer_request.request_id] if has_bridge else [])


@pytest.mark.parametrize("invalid", [
    "wrong-surface", "visible-text", "visible-attachment", "speech-input", "speech-output", "voice-id", "interaction",
    "no-frame", "full-control", "not-staged", "not-png", "invalid-offsets", "operator-scope", "false-marker", "no-marker",
])
def test_authenticated_observer_rejects_non_poll_or_mutable_inputs(observer_request, tmp_path, invalid):
    payload = observer_request.payload
    projection = payload["activity_context"]["projection"]
    attachment = payload["context_attachments"][0]
    code = VISION_OBSERVER_SCOPE_INVALID
    match invalid:
        case "wrong-surface":
            projection["surface"]["surface_id"] = "desktop:other"
        case "visible-text":
            payload["text"] = "Tell the user."
        case "visible-attachment":
            payload["attachments"] = [attachment]
        case "speech-input":
            payload["speech_input"] = True
        case "speech-output":
            payload["speech_output"] = True
        case "voice-id":
            payload["speech_voice_id"] = "private-voice"
        case "interaction":
            payload["interaction_response"] = {"kind": "input", "run_id": "run-test", "interaction_id": "input-test"}
        case "no-frame":
            payload["context_attachments"] = []
        case "full-control":
            payload["vision_capture_modes"] = {attachment["attachment_id"]: "full_control"}
        case "not-staged":
            attachment["temporary"] = False
        case "not-png":
            Path(attachment["local_path"]).write_bytes(b"not image data".ljust(attachment["size_bytes"], b" "))
        case "invalid-offsets":
            projection["fields"][0]["value"]["value"] = 0
        case "no-marker":
            del payload["beichen_trusted_host_scope"]["vision_observer"]
        case "operator-scope" | "false-marker":
            scope = payload["beichen_trusted_host_scope"]
            scope.update({"host_command_operator": True} if invalid == "operator-scope" else {"vision_observer": False})
            code = "beichen.conversation_host_scope_invalid"
    with pytest.raises(ValueError, match=code.replace(".", r"\.")):
        _validate(observer_request, tmp_path)


@pytest.fixture
def observer_event(observer_request, tmp_path):
    validated = _validate(observer_request, tmp_path)
    events = []

    def collect(event, **_):
        events.append(event)
        return SimpleNamespace(model_dump=lambda **_: {"accepted": True})

    NativeInteractionConnector().submit_text(
        None, text="watch for the blue dot", channel_id="local", model_id="local",
        workspace_id=validated["workspace_id"], session_id=validated["session_id"], actor_id=validated["actor_id"],
        external_event_id=observer_request.request_id, trusted_host_scope=validated["trusted_host_scope"],
        event_submitter=collect,
    )
    event, = events
    assert vision_observer_event_scope(event) == validated["trusted_host_scope"]
    return event


def _model_context(base, event):
    context = replace(
        base, event_id=event.event_id, source=event.source, actor=event.actor, session=event.session,
        reply_target=None, root_event=event, trigger_event=event, logical_work_thread=LogicalWorkThreadRef(),
        allow_legacy_model_without_invocation_grant=True,
    )
    assert vision_observer_context_scope(context) is not None
    return context


def test_cold_start_never_resumes_an_abandoned_observer(tmp_path, observer_event):
    first = _service(tmp_path / "restart")
    try:
        run = first.run_repository.register_event(
            observer_event, scheduling_key="private-observer", confirmation_policy=SameActorConfirmationPolicy(),
        )
        assert run.current_status == HubRunStatus.QUEUED
    finally:
        first.stop()
    recovered = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "restart")))
    recovered.bind_native_conversation_startup_owner(vision_observer_event_scope(observer_event)["owner_id"])
    recovered.start()
    try:
        record = recovered.run_repository.get(run.run_id)
        assert record.state.status == HubRunStatus.CANCELLED
        assert record.native_response_closed_reason == NATIVE_CONVERSATION_INTERRUPTED
        assert not recovered.run_repository.recover_runnable()
    finally:
        recovered.stop()


@pytest.mark.parametrize("capability_id", [
    "beichen.yichen.invoke_tool",
    "beichen.computer_use_programmatic.start",
    "engineering.fs.write_text",
    "beichen.outbound.send_text",  # Existing policy must still deny a tool that asks for confirmation.
])
def test_observer_executor_enforces_policy_even_with_a_broad_catalog(tmp_path, observer_event, capability_id):
    handler = FunctionHandler(lambda *_: {"value": 1})
    registration = CapabilityRegistration(definition=definition(capability_id, "test_vision_control"), handler=handler)
    registry, executor, _, catalog, base = setup_executor(
        tmp_path, [registration], policy=ConfirmationPolicy() if capability_id == "beichen.outbound.send_text" else None,
    )
    try:
        result, = executor.execute_ordered(
            [ToolCallItem(tool_name="test_vision_control", arguments={"value": 1})],
            catalog=catalog, context=_model_context(base, observer_event),
        ).results
        assert result.status == ToolExecutionStatus.DENIED
        assert result.error_code == HUB_CAPABILITY_POLICY_DENIED
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("acknowledged", [True, False])
def test_observer_alert_never_uses_other_routes_or_retries_uncertain_publication(tmp_path, observer_event, acknowledged):
    service = _service(tmp_path / "runtime")
    routes = OutboundRouteRegistry()
    calls, normal_live, recovery_events = [], [], []

    def publisher(run_id, intent):
        calls.append((run_id, intent))
        if not acknowledged:
            raise TimeoutError("host receipt missing")
        return {"accepted": True, "delivery_id": "desktop-test"}

    def unexpected_projection(*_):
        pytest.fail("observer consulted the normal/remote route providers")

    controller = OutboundMessagingController(
        service.outbound_intents, routes, desktop_sender=publisher, terminal_event_sink=recovery_events.append,
    )
    controller.bind_live_projection(normal_live.append, normal_live.append)
    toolset = OutboundMessagingCapabilityProvider(
        controller, qq_targets=unexpected_projection, additional_routes=unexpected_projection,
    ).load()
    registry, executor, _, _, base = setup_executor(tmp_path, toolset)
    try:
        context = _model_context(base, observer_event)
        scope = vision_observer_event_scope(observer_event)
        owner, principal = scope["owner_id"], scope["principal_id"]
        ordinary = controller.project_routes(
            owner_id=owner, principal_id=principal, session_id="ordinary-session", workspace_id=scope["workspace_id"],
            qq_targets=(SimpleNamespace(enabled=True, target_kind="private", target_id="hidden-contact"),),
        )
        assert {route["channel_kind"] for route in ordinary} == {"desktop_conversation", "qq_private"}
        list_routes, send = [item.handler for item in toolset]
        route, = list_routes.execute({}, context)["routes"]
        assert route["channel_kind"] == "desktop_conversation"
        assert "physical_target" not in route
        arguments = {"text": "Blue dot observed", "reason": "matched observation", "idempotency_key": "first"}
        for external in ordinary:
            with pytest.raises(HubRuntimeError) as wrong_target:
                send.execute({**arguments, "route_id": external["route_id"]}, context)
            assert wrong_target.value.code == OUTBOUND_ROUTE_CHANGED
        assert not calls
        assert controller.list_routes(owner, principal) == ordinary

        intent_ids = []
        for key in ("first", "fresh-model-key"):
            sent = {**arguments, "route_id": route["route_id"], "idempotency_key": key}
            if acknowledged:
                result = send.execute(sent, context)
                assert result["accepted"] is True and result["state"] == "acked"
                intent_ids.append(result["intent_id"])
            else:
                with pytest.raises(HubRuntimeError) as uncertain:
                    send.execute(sent, context)
                assert uncertain.value.code == OUTBOUND_PUBLICATION_UNCERTAIN
                intent_ids.append(uncertain.value.details["intent_id"])
        assert len(set(intent_ids)) == len(calls) == 1
        run_id, intent = calls[0]
        assert run_id == str(context.run_id) == intent.origin_run_id
        assert intent.physical_target["session_id"] == observer_event.session.session_id
        with pytest.raises(HubRuntimeError) as conflict:
            send.execute({**sent, "text": "different alert"}, context)
        assert conflict.value.code == OUTBOUND_IDEMPOTENCY_CONFLICT
        assert not normal_live and not recovery_events
    finally:
        executor.stop()
        registry.stop()
        service.stop()


def test_managed_observer_exposes_only_alert_tools_and_settles_from_native_receipt(observer_request, tmp_path, monkeypatch):
    list_name, send_name = "beichen_outbound_list_routes", "beichen_outbound_send_text"
    request = observer_request
    alerted = []

    class ObserverHost(_TrustedActivityHostGateway):
        def request(self, *, parent_request_id, operation, payload, **kwargs):
            if parent_request_id == request.request_id and operation == "yichen.outbound.desktop_publish":
                alerted.append(payload)
                return {"accepted": True, "delivery_id": "desktop-test-receipt"}
            if parent_request_id == request.request_id:
                assert operation in {"xingshi.identity.resolve", "beichen.governance.project"}
            return super().request(parent_request_id=parent_request_id, operation=operation, payload=payload, **kwargs)

    def tool_call(name, arguments):
        return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(
            call_id=f"call_{name}", name=name, arguments=arguments,
        ))])

    class ObserverModel(FakeGateway):
        def invoke(self, model_request, **kwargs):
            kwargs.pop("execution", None)
            assert sidecar.application.runtime.activity_snapshot() == []
            assert {tool.name for tool in model_request.tools} == {list_name, send_name}
            if len(self.requests) == 0:
                self.outputs.append(tool_call(list_name, {}))
            elif len(self.requests) == 1:
                route_message = [item for item in model_request.input.messages if item.role == "tool"][-1]
                result = json.loads(route_message.content[0].text)
                assert result["status"] == "succeeded", result
                route, = result["output"]["routes"]
                self.outputs.append(tool_call(send_name, {
                    "route_id": route["route_id"], "text": "Blue dot observed",
                    "reason": "matching screenshot", "idempotency_key": "alert-1",
                }))
            else:
                result_message = [item for item in model_request.input.messages if item.role == "tool"][-1]
                result = json.loads(result_message.content[0].text)
                assert result["status"] == "succeeded", result
                assert result["output"]["state"] == "acked"
                self.outputs.append(ChatOutput(items=[TextOutputItem(text="Private model completion; never display this.")]))
            return super().invoke(model_request, **kwargs)

    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    observer_attachment = request.payload["context_attachments"][0]
    path = roots.data_root / "uploads" / "observer.png"
    path.parent.mkdir(parents=True)
    path.write_bytes(Path(observer_attachment["local_path"]).read_bytes())
    observer_attachment["local_path"] = str(path)
    sidecar = SidecarApplicationRuntime(roots)
    host = ObserverHost()
    sidecar.start(host_gateway=host)
    try:
        model = ObserverModel([])
        monkeypatch.setattr(sidecar.application.agent_runner, "_gateway", model)
        submitted = CaptureResponder()
        sidecar.handle(request, submitted, threading.Event())
        assert submitted.failure is None, submitted.failure
        run_id = submitted.result["run_id"]
        poll = SidecarRequest("read-observer-terminal", "conversation.poll", request.trace,
                             {"request_id": request.request_id}, request.max_output_bytes)
        deadline = time.monotonic() + 5
        while True:
            response = CaptureResponder()
            sidecar.handle(poll, response, threading.Event())
            state = sidecar.application.runtime.get_run(run_id)
            assert response.failure is None, (response.failure, state.failure_message, host.calls)
            assert response.events == []
            if response.result["status"] != "pending":
                break
            assert time.monotonic() < deadline, "observer run never reached a terminal"
            time.sleep(0.025)
        assert response.result["status"] == "completed" and response.result["run_id"] == run_id
        assert len(model.requests) == 3
        alert, = alerted
        assert alert == {"intent_id": alert["intent_id"], "session_id": request.payload["session_id"],
                         "text": "Blue dot observed"}
        assert sidecar.application.runtime.inspect_run_responses(run_id) == ()
        assert sidecar.conversation_history.list_messages(
            workspace_id=request.payload["workspace_id"], actor_id=request.payload["actor_id"],
            session_id=request.payload["session_id"],
        )["messages"] == []
    finally:
        sidecar.stop()
