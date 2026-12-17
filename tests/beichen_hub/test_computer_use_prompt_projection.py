from __future__ import annotations

import base64
import json
import os
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    AgentConfig, AgentRunner, BeichenHubRuntime, CapabilitiesConfig, CapabilityExecutor,
    CapabilityRegistry, HubRunStatus, HubRuntimeConfig, JsonPersonaStateStore, ModelRoute, PromptManager,
)
from core.beichen_hub.agent.messages import page_capture_model_messages, tool_results_to_messages
from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.capabilities.yichen_gateway import (
    CURRENT_CAPABILITIES_TOOL_ID, DESCRIBE_OPERATION, INVOKE_OPERATION, MODULE_COMMANDS_TOOL_ID,
    PREPARE_OPERATION, SEARCH_OPERATION, WORKBENCH_TASK_SUBMIT_TOOL_ID, YichenGatewayCapabilityProvider,
)
from core.beichen_hub.capture_evidence import COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER
from core.beichen_hub.contracts.capability import COMPUTER_USE_CAPTURE_TOOL_ID as CAPTURE
from core.beichen_hub.processor import capture_run_model_scope
from core.beichen_hub.prompting.computer_use import FRAME_GUIDANCE
from core.beichen_hub.prompting.vision_caption import ImageCaptionService, VISION_ONLY_CAPTION_INSTRUCTIONS
from core.beichen_hub.response_projector import project_tool_result_attachments
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.service import RuntimeStateService
from core.llm_core import ChatOutput, Operation, RuntimeConfig, ToolCall, ToolCallOutputItem
from core.llm_core.artifacts import ArtifactError, ArtifactManager
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .runtime_factories import message_event
from .test_agent_runner import FakeGateway, RecordingRecorder, final_output, wait_until
from .test_capture_gateway_pipeline import _capture_response, _computer_use_fixture, _pipeline
from .test_native_media_qa023 import frozen_test_routes, invoke_primary
from .test_vision_caption import _Gateway
from .test_yichen_gateway_capabilities import AllowPolicy, FakeBridge


ACCESS = "yichen.computer_use.request_access"
ENTER = "yichen.computer_use.enter"
CLICK = "yichen.computer_use.pointer_click"
STOP = "yichen.computer_use.stop"
READ = "yichen.resource.read"
FIRST_FRAME = "frame:" + "a" * 32
NEXT_FRAME = "frame:" + "c" * 32
SCOPE = dict(owner_id="owner-1", principal_id="user-1", workspace_id="workspace-1",
             desktop_session_id="session-1", desktop_worker_generation=7)
POINT = {"frame_ref": FIRST_FRAME, "frame_width": 9, "frame_height": 5, "x": 3, "y": 2}


class _Host(FakeBridge):
    """Synthetic native receipts only. The real gateway, grants and model loop still run."""

    def __init__(self, path, *, input_unknown=False):
        super().__init__("ready")
        self.path = path
        self.input_unknown = input_unknown
        self.prepared = {}
        self.captures = []
        self.inputs = []

    def request(self, run_id, operation, payload):
        query = payload.get("query")
        if operation == SEARCH_OPERATION and query == "Computer Use":
            payload = {**payload, "query": ACCESS}
        response = super().request(run_id, operation, payload)
        if operation == SEARCH_OPERATION:
            if query in (WORKBENCH_TASK_SUBMIT_TOOL_ID, MODULE_COMMANDS_TOOL_ID):
                response.update(packages=[], tools=[], total=0)
            elif str(payload.get("query")).startswith("yichen.computer_use."):
                response["packages"][0].update(package_id="yichen.computer_use", display_name="Computer Use",
                                                summary="Local foreground external window control")
                response["tools"][0].update(package_id="yichen.computer_use")
        elif operation == DESCRIBE_OPERATION:
            target = payload["tool_id"]
            properties = {}
            if target == ACCESS:
                properties = {"application": {"type": "string"}}
            elif target == CLICK:
                properties = {key: {"type": "string" if key == "frame_ref" else "integer"} for key in POINT}
            response["definition"]["input_schema"] = {
                "type": "object", "properties": properties, "required": list(properties), "additionalProperties": False,
            }
        elif operation == PREPARE_OPERATION:
            ref = str(payload["invocation_id"])
            self.prepared[ref] = payload
            response["preparation_id"] = ref
        elif operation == INVOKE_OPERATION:
            prepared = self.prepared.pop(payload["preparation_id"])
            target, call_id = prepared["tool_id"], prepared["invocation_id"]
            if target == CLICK and self.input_unknown:
                self.inputs.append(call_id)
                raise SidecarHostGatewayError("sidecar.host_request_timed_out")
            native = {"tool_id": target, "call_id": call_id, "status": "succeeded"}
            if target == CURRENT_CAPABILITIES_TOOL_ID:
                return native | {"output": {"content": "Search the YiChen tool directory as needed."}}
            if target in (ACCESS, ENTER, STOP):
                state = {ACCESS: "authorized", ENTER: "active", STOP: "stopped"}[target]
                return native | {"output": {"session_state": state, "native_input_qualified": True,
                                             "stop_reason": None, "remaining_ms": 60_000}}
            if target == CLICK:
                assert prepared["arguments"] == POINT
                self.inputs.append(call_id)
                return native | {"output": {"call_id": call_id, "operation": "pointer_click",
                                             "status": "input_inserted", "application_effect_verified": False}}
            if target == CAPTURE:
                captured, _, _, _ = _computer_use_fixture(self.path, time.time_ns() // 1_000_000)
                frame = FIRST_FRAME if not self.captures else NEXT_FRAME
                self.captures.append(frame)
                output = captured["output"]
                attachment = output["_response_attachments"][0]
                attachment["attachment_id"] = "att_" + frame[6:]
                attachment["metadata"]["frame_ref"] = output["frame_ref"] = frame
                # An opaque-looking receipt is not suitable after redaction either.
                artifact_ref = f"page-capture-{output['artifact']['content_digest'][:16]}-{frame[6:]}"
                output["artifact"]["artifact_ref"] = attachment["metadata"]["artifact_ref"] = artifact_ref
                if self.inputs:
                    output["readback"] = {"input_call_id": self.inputs[0], "input_frame_ref": FIRST_FRAME,
                                          "capture_call_id": call_id, "frame_ref": frame,
                                          "application_effect_verified": False}
                return native | {"output": output}
            if target == READ:
                return native | {"output": {"content": "ordinary first-party read"}}
            raise AssertionError(f"unexpected fixture tool {target}")
        return response


def _provider_call(call_id, name, arguments=None):
    return ToolCallOutputItem(tool_call=ToolCall(call_id=call_id, name=name, arguments=arguments or {}))


def _invoke(call_id, tool_id, arguments=None):
    return _provider_call(call_id, "yichen_invoke_tool", {"call": {"tool_id": tool_id, "arguments": arguments or {}}})


def _describe(tool_id):
    return _provider_call("describe-" + tool_id, "yichen_describe_tool", {"tool_id": tool_id})


def _round(*calls):
    return ChatOutput(items=list(calls))


@pytest.mark.parametrize("ending", ["feedback", "double_capture", "capture_and_input", "capture_and_stop", "unknown"])
def test_wire_guidance_is_current_step_only_and_keeps_standard_tool_discovery(tmp_path, ending):
    if ending == "capture_and_input":
        action_rounds = [_round(_invoke("capture-a", CAPTURE), _invoke("mixed", CLICK, POINT))]
    elif ending in ("double_capture", "capture_and_stop"):
        sibling = CAPTURE if ending == "double_capture" else STOP
        action_rounds = [_round(_invoke("capture-a", CAPTURE), _invoke("mixed", sibling))]
    else:
        action_rounds = [_round(_invoke("capture-a", CAPTURE)), _round(_invoke("one-input", CLICK, POINT))]
    if ending == "feedback":
        action_rounds.extend([_round(_invoke("capture-b", CAPTURE)), _round(_invoke("ordinary-read", READ))])
    chat = FakeGateway([
        final_output("plain chat"),
        _round(_provider_call("directory", "yichen_current_capabilities")),
        _round(_provider_call("search", "yichen_search_tools", {"query": "Computer Use"})),
        _round(_describe(ACCESS), _describe(ENTER), _describe(READ), _describe(STOP)),
        _round(_invoke("authorization-only", ACCESS, {"application": "fixture.exe"})),
        _round(_invoke("enter", ENTER)),
        _round(_describe(CAPTURE), _describe(CLICK)),
        *action_rounds,
        final_output(),
    ])
    host = _Host(tmp_path, input_unknown=ending == "unknown")
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    runtime = None
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        registry = CapabilityRegistry(
            providers=(YichenGatewayCapabilityProvider(host, disclosure_repository_provider=lambda: state.capability_disclosures),),
            persona_store=persona, config=CapabilitiesConfig(),
        )
        recorder = RecordingRecorder()
        executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions,
                                      policy=AllowPolicy())
        manager = PromptManager(persona_store=persona, tool_navigation_provider=registry,
                                disclosure_repository=state.capability_disclosures)
        runner = AgentRunner(prompt_manager=manager, gateway=chat, capability_executor=executor, recorder=recorder,
                             config=AgentConfig(max_active_seconds=30), allow_legacy_unprojected_input=True)
        runtime = BeichenHubRuntime(processor=runner, config=HubRuntimeConfig(worker_threads=1,
                                     coordinator_interval_seconds=0.005), components=(registry, executor), recorder=recorder)
        event = message_event("visible-cu-fixture", text="请处理 fixture.exe 的一个目标，并核对变化。")
        event = event.model_copy(update={
            "source": event.source.model_copy(update={"metadata": {"beichen_trusted_host_scope": SCOPE}}),
            "execution": event.execution.model_copy(update={"model_route": ModelRoute(channel_id="chat", model_id="chat")}),
        })
        route, _ = frozen_test_routes(tmp_path, event, maximum=2_097_152)
        runtime.start()
        for inbound in (message_event("ordinary", text="你好。认识 Computer Use 这个词吗？"), event):
            submitted = runtime.submit_event(inbound, _admitted_model_snapshot=route.model_snapshot)
            wait_until(lambda: runtime.get_run(submitted.run_id).status not in {HubRunStatus.QUEUED, HubRunStatus.RUNNING})
            completed = runtime.get_run(submitted.run_id)
            expected = HubRunStatus.FAILED if ending == "unknown" and inbound is event else HubRunStatus.COMPLETED
            assert completed.status == expected, "\n".join([
                str(completed.failure_code), str(completed.failure_message),
                *(f"{item.llm_name}: {item.error_message or item.status} {item.output}"
                  for item, _ in recorder.results if item.error_code),
            ])
        assert len(chat.outputs) == int(ending == "unknown")

        version = route.model_snapshot.routes._routes[("chat", "chat", Operation.CHAT)]
        core_config = RuntimeConfig()
        adapter = OpenAIAdapter(version.channel, core_config, ArtifactManager(core_config.media, base_dir=tmp_path))
        try:
            payloads = [adapter._chat_completions_payload(request, stream=False) for request in chat.requests]
        finally:
            adapter.close()

        texts = [json.dumps(payload["messages"], ensure_ascii=False) for payload in payloads]
        schemas = [json.dumps(payload.get("tools", []), ensure_ascii=False) for payload in payloads]
        assert all("runtime_guidance" not in text and FRAME_GUIDANCE not in text for text in texts[:6])
        assert all("yichen.computer_use." not in schema for schema in schemas[:4])
        assert "Local foreground external window control" in texts[4]
        assert "yichen_describe_tool" in schemas[4] and CLICK not in schemas[5]
        assert [i for i, text in enumerate(texts) if "外部窗口已进入控制" in text] == [6]
        assert all(FRAME_GUIDANCE not in wire and "runtime_guidance" not in wire for wire in schemas)

        if ending == "feedback":
            assert [i for i, text in enumerate(texts) if FRAME_GUIDANCE in text] == [8, 10]
            assert [texts[i].count(FRAME_GUIDANCE) for i in (8, 10)] == [1, 1]
            assert [i for i, text in enumerate(texts) if "输入回执不是应用效果" in text] == [9]
            assert FIRST_FRAME in texts[8] and CLICK in schemas[8] and CAPTURE in schemas[8]
            assert NEXT_FRAME in texts[10] and host.inputs[0] in texts[10]
            assert "关联不证明应用效果" in texts[10]
            assert "ordinary first-party read" in texts[-1]
            assert NEXT_FRAME[6:] not in texts[-1]
        elif ending == "unknown":
            assert [i for i, text in enumerate(texts) if FRAME_GUIDANCE in text] == [8]
            assert len(texts) == 9 and len(host.inputs) == 1
            uncertain, = [result for result, _ in recorder.results if result.status.value == "uncertain"]
            assert "Read status for the original call" in uncertain.error_message
            assert "do not replay it or switch control paths" in uncertain.error_message
            assert uncertain.output["call_id"] == host.inputs[0]
        else:
            assert not any(FRAME_GUIDANCE in text for text in texts)
            assert NEXT_FRAME[6:] not in texts[-1]
            if ending != "capture_and_input":
                assert FIRST_FRAME[6:] not in texts[-1]
            assert "data:image/png" not in texts[-1]

        for result, _error in recorder.results:
            if result.capture_tool_id == CAPTURE:
                assert result.output["output"]["frame_ref"] in host.captures
                assert result.response_attachments[0].attachment_id.startswith("att_")
    finally:
        if runtime is not None:
            runtime.stop()
        state.stop()


@pytest.mark.parametrize("case", ["caption", "caption_failed", "caption_expired", "caption_route_missing",
                                  "wrong_workspace", "invalid_bytes"])
def test_frame_reference_only_reaches_primary_with_admitted_current_evidence(tmp_path, monkeypatch, case):
    now = time.time_ns() // 1_000_000
    response, scope, call_id, frame = _computer_use_fixture(tmp_path, now)
    with _pipeline(tmp_path, response, tool_call_id=call_id, trusted_host_scope=scope) as (
        executor, catalog, context, call, _, _,
    ):
        result, = executor.execute_ordered([call], catalog=catalog, context=context).results
        evidence, = page_capture_model_messages([result], expected_owner_id="owner-1", expected_workspace_id="workspace-1",
                                                 expected_generation=7, now_unix_ms=now)
        tool, = tool_results_to_messages([call], [result])
        assert frame[6:] not in tool.content[0].text
        assert result.output["output"]["frame_ref"] == frame
        event = context.root_event
        if case == "wrong_workspace":
            event = event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
                "beichen_trusted_host_scope": {**scope, "workspace_id": "wrong"},
            }})})
        use_caption = case.startswith("caption")
        run, _ = frozen_test_routes(tmp_path, event, vision=set() if use_caption else None, maximum=2_097_152)
        run.run_state.run_id = result.run_id
        if case == "caption_route_missing":
            published = run.model_snapshot.routes
            chat = published._routes[("chat", "chat", Operation.CHAT)].channel
            state = SimpleNamespace(
                llm_core_runtime=SimpleNamespace(capture_routes=lambda: published, config_store=SimpleNamespace(
                    require_channel_publication=lambda: None,
                    load_registered_channels=lambda: SimpleNamespace(catalog_revision=published.revision, channels=[chat]),
                )),
                model_role_settings=SimpleNamespace(get=lambda **_: {
                    "roles": {"primary_chat": run.model_snapshot.primary, "vision": run.model_snapshot.vision},
                    "routes": [{**run.model_snapshot.vision, "operations": [Operation.CHAT.value]}],
                }),
                _primary_personality_route=lambda: run.model_snapshot.primary,
            )
            run.model_snapshot = BeichenApplication._capture_run_models(state)
            assert run.model_snapshot.vision["enabled"] and ("vision", "vision", Operation.IMAGE_UNDERSTANDING) not in run.model_snapshot.routes._routes
        if case == "invalid_bytes":
            (tmp_path / "capture.png").write_bytes(b"no longer the trusted image")
        if use_caption:
            gateway = _Gateway(text=None if case == "caption_failed" else "synthetic visual description")
            with capture_run_model_scope(run):
                evidence = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway).caption_user_message(
                    evidence, run_id=run.run_state.run_id, invocation_id="fixture",
                )
            assert len(gateway.calls) == int(case != "caption_route_missing")
            if gateway.calls:
                assert frame not in gateway.calls[0][0].input.messages[0].content[0].text
        if case == "caption_expired":
            monkeypatch.setattr("core.beichen_hub.prompting.model_media.time",
                                SimpleNamespace(time_ns=lambda: (now + 60_001) * 1_000_000))
        wire = invoke_primary(run, [tool, evidence])
        dumped = json.dumps(wire.input.model_dump(mode="json"), ensure_ascii=False)
        assert all(part.type == "text" for message in wire.input.messages for part in message.content)
        assert dumped.count(FRAME_GUIDANCE) == int(case == "caption")
        assert dumped.count(frame) == int(case == "caption")
        assert "att_" + frame[6:] not in dumped
        if case == "caption_route_missing":
            assert "model_route_not_admitted" in dumped


@pytest.mark.parametrize("case", ["window_role", "display_original", "wrong_call", "wrong_target", "action_reference",
                                  "wrong_id", "wrong_generation", "wrong_run", "changed_bytes", "expired"])
def test_explicit_cu_read_only_capture_keeps_distinct_verified_evidence(tmp_path, monkeypatch, case):
    target = {"kind": "window", "application": "fixture.exe"} if case == "window_role" else {"kind": "display", "display": "2"}
    now = time.time_ns() // 1_000_000
    response, scope, call_id, frame = _computer_use_fixture(tmp_path, now)
    receipt = response["output"]
    artifact = receipt["artifact"]
    attachment, = receipt["_response_attachments"]
    metadata = attachment["metadata"]
    metadata.pop("frame_ref")
    metadata.pop("yichen_computer_use_capture")
    receipt.pop("frame_ref")
    metadata[COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER] = True
    metadata["captured_view_id"] = artifact["captured_view_id"] = "cu-observe-" + "e" * 32
    metadata["observation_target"] = receipt["observation_target"] = target
    attachment["attachment_id"] = "att_" + artifact["content_digest"][:32]
    if case == "wrong_call":
        response["call_id"] = "call_" + "f" * 32
    elif case == "wrong_target":
        metadata["observation_target"] = receipt["observation_target"] = {"kind": "display", "display": "primary"}
    elif case == "action_reference":
        receipt["frame_ref"] = frame
    elif case == "wrong_id":
        attachment["attachment_id"] = "att_" + frame[6:]
    elif case == "wrong_generation":
        metadata["generation"] = artifact["generation"] = 8
    schema = {"type": "object", "properties": {"target": {"type": "object"}},
              "required": ["target"], "additionalProperties": False}
    with _pipeline(tmp_path, response, tool_arguments={"target": target}, argument_schema=schema,
                   tool_call_id=call_id, trusted_host_scope=scope) as (executor, catalog, context, call, _, _):
        result, = executor.execute_ordered([call], catalog=catalog, context=context).results
        tool, = tool_results_to_messages([call], [result])
        assert frame[6:] not in tool.content[0].text and attachment["attachment_id"] not in tool.content[0].text
        if case in {"wrong_call", "wrong_target", "action_reference", "wrong_id", "wrong_generation"}:
            assert result.status.value == "failed" and not result.response_attachments
            return
        assert result.status.value == "succeeded" and result.capture_tool_id == CAPTURE
        assert result.output["output"]["observation_target"] == target
        evidence, = page_capture_model_messages([result], expected_owner_id="owner-1", expected_workspace_id="workspace-1",
                                                 expected_generation=7, now_unix_ms=now,
                                                 local_document_run=(str(result.run_id), 1),
                                                 allow_computer_use_action=False)
        expected = (tmp_path / "capture.png").read_bytes()
        run, _ = frozen_test_routes(tmp_path, context.root_event, vision=set() if case == "window_role" else None,
                                    maximum=2_097_152)
        if case != "wrong_run":
            run.run_state.run_id = result.run_id
        if case == "changed_bytes":
            (tmp_path / "capture.png").write_bytes(b"0" * len(expected))
        elif case == "expired":
            monkeypatch.setattr("core.beichen_hub.prompting.model_media.time",
                                SimpleNamespace(time_ns=lambda: (now + 60_001) * 1_000_000))
        elif case == "window_role":
            gateway = _Gateway(text="read-only window description")
            with capture_run_model_scope(run):
                evidence = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway).caption_user_message(
                    evidence, run_id=run.run_state.run_id, invocation_id="fixture",
                )
            ((caption_request, _, _),) = gateway.calls
            prompt, image = caption_request.input.messages[0].content
            assert VISION_ONLY_CAPTION_INSTRUCTIONS in prompt.text and FRAME_GUIDANCE not in prompt.text
            assert expected == base64.b64decode(image.media.sources[0].value)
        wire = invoke_primary(run, [tool, evidence])
        dumped = json.dumps(wire.input.model_dump(mode="json"), ensure_ascii=False)
        assert FRAME_GUIDANCE not in dumped and frame not in dumped and "frame_ref" not in dumped
        images = [part for message in wire.input.messages for part in message.content if part.type == "image"]
        if case == "display_original":
            image, = images
            assert expected == base64.b64decode(image.media.sources[0].value)
        else:
            assert not images
        if case == "window_role":
            assert "read-only window description" in dumped


@pytest.mark.parametrize("kind", ["read_only", "action", "page", "vision"])
@pytest.mark.parametrize("defect", [None, "changed", "other_owner", "other_generation", "other_nonce"])
@pytest.mark.parametrize("verbatim_profile", [False, True] if os.name == "nt" else [False])
def test_installed_capture_is_only_one_model_input_outside_profile(tmp_path, kind, defect, verbatim_profile):
    """The desktop owns page-captures next to, not inside, the model's media roots."""
    now = time.time_ns() // 1_000_000
    owner = "e" * 64
    response, scope, call_id, _ = _computer_use_fixture(tmp_path, now)
    scope.update(owner_id=owner, host_command_operator=True)
    if kind == "page":
        response = _capture_response(tmp_path, now=now)
    receipt = response["output"]
    attachment, = receipt["_response_attachments"]
    metadata = attachment["metadata"]
    metadata["owner_person_id"] = owner
    extra = {}
    if kind in {"read_only", "vision"}:
        target = {"kind": "window", "application": "fixture.exe"}
        receipt.pop("frame_ref")
        metadata.pop("frame_ref")
        metadata.pop("yichen_computer_use_capture")
        metadata[COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER] = True
        metadata["captured_view_id"] = receipt["artifact"]["captured_view_id"] = "cu-observe-" + "f" * 32
        metadata["observation_target"] = receipt["observation_target"] = target
        attachment["attachment_id"] = "att_" + metadata["content_digest"][:32]
        extra = {"tool_arguments": {"target": target},
                 "argument_schema": {"type": "object", "properties": {"target": {"type": "object"}},
                                     "required": ["target"], "additionalProperties": False}}
    profile = tmp_path / "beichen" / owner
    if verbatim_profile:
        # The Windows sidecar receives a canonicalized profile as well as a canonical capture.
        profile = type(profile)("\\\\?\\" + str(profile))
    png = tmp_path / "beichen" / "page-captures" / ("b" * 64 if defect == "other_owner" else owner)
    png /= "8" if defect == "other_generation" else "7"
    png /= f"pending-{('c' if defect == 'other_nonce' else 'a') * 32}.png"
    png.parent.mkdir(parents=True)
    (tmp_path / "capture.png").rename(png)
    expected = png.read_bytes()
    attachment["locators"][0]["value"] = ("\\\\?\\" if os.name == "nt" else "") + str(png)
    with _pipeline(tmp_path, response, tool_call_id=call_id, trusted_host_scope=scope, **extra) as (
        executor, catalog, context, call, _, _,
    ):
        result, = executor.execute_ordered([call], catalog=catalog, context=context).results
        assert result.status.value == "succeeded"
        evidence = page_capture_model_messages([result], expected_owner_id=owner, expected_workspace_id="workspace-1",
                                               expected_generation=7, now_unix_ms=now,
                                               local_document_run=(str(result.run_id), 1))
        run, encoder = frozen_test_routes(profile, context.root_event, vision=set() if kind == "vision" else None)
        run.run_state.run_id = result.run_id
        with pytest.raises(ArtifactError):
            encoder.artifacts.validate_local_path(str(png))
        if defect == "changed":
            png.write_bytes(b"X" * len(expected))
        if kind == "vision":
            gateway = _Gateway(text="read-only description")
            with capture_run_model_scope(run):
                for message in evidence:
                    ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway).caption_user_message(
                        message, run_id=run.run_state.run_id, invocation_id="fixture",
                    )
            requests = [call[0] for call in gateway.calls]
        else:
            requests = [invoke_primary(run, tool_results_to_messages([call], [result]) + evidence)]
        images = [part for request in requests for message in request.input.messages
                  for part in message.content if part.type == "image"]
        assert (len(project_tool_result_attachments([result])), len(images)) == (0, int(defect is None))
        if images:
            assert base64.b64decode(images[0].media.sources[0].value, validate=True) == expected
        with pytest.raises(ArtifactError):
            encoder.artifacts.validate_local_path(str(png))
