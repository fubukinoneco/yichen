"""Offline wire check of a persisted Workbench conversation's read-only capture."""

from base64 import b64encode
from hashlib import sha256
import json
from pathlib import Path
from shutil import copytree
from uuid import uuid4

import httpx
import pytest

from core.beichen_hub.model_roles import ModelRoleSettings
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.conversation_computer_use import CAPTURE_ACTION, HOST_OPERATION, HOST_ROUTE, _declaration
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.beichen_hub.test_furnace_existing_conversation_reopen import _send_and_wait
from tests.beichen_hub.test_furnace_private import _mock_openai_wire, _row, _setup
from tests.beichen_hub.test_furnace_workbench_consumer import _Relay
from tests.conversation_framework.test_computer_use_capture import _PNG
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_MAIN, _VISION = "cu-chat", "cu-vision"
_MODEL = "m"
_TARGET = {"kind": "window", "application": "fixture.exe"}
_OBSERVATION = "Describe one screenshot of the selected synthetic window."
_VISION_PROMPT = "Describe only what is visible in the provided fixture image."
_CAPTION = "Fixture caption from the specialist."
_ANSWER = "Capture evidence handled."
_FOLLOWUP = "Reply without collecting another screenshot."
_FOLLOWUP_ANSWER = "No new capture."


def _image_urls(body):
    return [part["image_url"]["url"] for message in body["messages"] if isinstance(message.get("content"), list)
            for part in message["content"] if part["type"] == "image_url"]


@pytest.mark.parametrize("vision_enabled", [False, True], ids=["direct", "caption"])
def test_capture_uses_only_the_selected_physical_image_channel(tmp_path, monkeypatch, request, vision_enabled):
    main = _row(_MAIN, model=_MODEL, endpoint=f"https://{_MAIN}.invalid/v1",
        api_key="fixture-chat-key", operations={Operation.CHAT})
    main.models[0].provider_model = "fixture-text-only"
    main.models[0].capabilities = {"tool_calling"}
    vision = _row(_VISION, model=_MODEL, endpoint=f"https://{_VISION}.invalid/v1",
        api_key="fixture-vision-key", operations={Operation.IMAGE_UNDERSTANDING})
    vision.channel_role = "vision"
    vision.models[0].provider_model = "fixture-image-specialist"
    vision.models[0].capabilities = {"vision_input"}
    channels = (main, vision)
    settings = ModelRoleSettings(tmp_path / "roles.json", lambda: [
        {"channel_id": row.channel_id, "model_id": row.models[0].model_id,
         "operations": sorted(row.models[0].operations), "selectable": True} for row in channels])
    settings.update({"roles": {"vision": {
        "enabled": vision_enabled, "channel_id": _VISION, "model_id": _MODEL, "caption_prompt": _VISION_PROMPT,
    }}})

    tool_name = tool_function_name(_declaration()[2].descriptor_ref)
    capture_calls, wires = [], []
    encoded_png = b64encode(_PNG).decode("ascii")
    png_sha = sha256(_PNG).hexdigest()

    def provider(http_request):
        body = json.loads(http_request.content)
        host = http_request.url.host
        wires.append((host, http_request.url.path, http_request.headers.get("authorization"), body))
        if host == f"{_VISION}.invalid":
            message, finish = {"content": _CAPTION}, "stop"
        elif len(wires) == 1:
            assert tool_name in {tool["function"]["name"] for tool in body["tools"]}
            message = {"content": "", "tool_calls": [{"id": "capture-fixture", "type": "function", "function": {
                "name": tool_name, "arguments": json.dumps({"target": _TARGET}),
            }}]}
            finish = "tool_calls"
        elif body["messages"][-1] == {"role": "user", "content": _FOLLOWUP}:
            message, finish = {"content": _FOLLOWUP_ANSWER}, "stop"
        else:
            message, finish = {"content": _ANSWER}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    _mock_openai_wire(monkeypatch, provider)
    owner, core, gateway, checkpoint, _, _ = _setup(
        tmp_path, monkeypatch, channels, stub=False, read_model_roles=settings.get)
    request.addfinalizer(gateway.stop)
    request.addfinalizer(owner.close)
    relay = _Relay(owner, checkpoint)
    host_gateway = SidecarHostGateway()
    original_request = host_gateway.request

    def host_request(*, operation, **kwargs):
        if operation.startswith("host.furnace."):
            return relay.request(operation=operation, **kwargs)
        if operation != HOST_OPERATION or kwargs["payload"].get("action") != CAPTURE_ACTION:
            return original_request(operation=operation, **kwargs)
        assert kwargs["parent_request_id"] == HOST_ROUTE
        source = kwargs["payload"]["payload"]
        capture_calls.append(source)
        return {"status": "captured", "capture_id": source["capture_id"], "byte_length": len(_PNG),
                "sha256": png_sha, "bytes_base64": encoded_png}

    monkeypatch.setattr(host_gateway, "request", host_request)
    repo, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(repo / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host_gateway)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})

    def dispatch(operation, payload):
        reply = _call(runtime, operation, payload)
        assert reply.failure is None, (operation, reply.failure, relay.errors, [action for action, _ in relay.requests])
        return reply.completed

    def native(operation, **payload):
        return dispatch(NATIVE_INVOKE, {"owner_person_id": "person-id", "subject_id": "fixture-subject",
            "workspace_id": "fixture-workspace", "identity_epoch": "epoch-1", "computer_use_capture_available": True,
            "operation": operation, "payload": payload})

    try:
        runtime.start()
        monkeypatch.setattr(checkpoint, "request", lambda *, payload, **_: runtime.check_furnace_effect(payload))
        model_ref = provider_model_option_ref(_MAIN, _MODEL)
        config = dispatch("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        assert dispatch("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": config["settings"]["settings_revision"], "caller_idempotency_key": "cu-channel-fixture",
            "patch": {"default_main_model_ref": model_ref},
        })["disposition"] == "applied"
        session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                         title="Offline Computer Use", permission_mode="full")["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        turn, events = _send_and_wait(native, scope, _OBSERVATION, model_ref, _ANSWER)
        following_turn, _ = _send_and_wait(native, scope, _FOLLOWUP, model_ref, _FOLLOWUP_ANSWER,
                                          cursor=events[-1]["sequence"])
    finally:
        runtime.stop()

    assert following_turn != turn
    [capture] = capture_calls
    assert capture["target"] == _TARGET and capture["source_turn_id"] == turn
    assert {key: capture["scope"][key] for key in scope} == scope
    assert encoded_png not in json.dumps(events)

    recipients = [_MAIN] + ([_VISION] if vision_enabled else []) + [_MAIN, _MAIN]
    identities = {
        _MAIN: ("Bearer fixture-chat-key", "fixture-text-only"),
        _VISION: ("Bearer fixture-vision-key", "fixture-image-specialist"),
    }
    assert [(host, path, auth, body["model"]) for host, path, auth, body in wires] == [
        (f"{recipient}.invalid", "/v1/chat/completions", *identities[recipient]) for recipient in recipients]
    assert [_image_urls(body) for _, _, _, body in wires] == [
        [], ["data:image/png;base64," + encoded_png], *([[]] if vision_enabled else []), [],
    ]
    first, evidence, later = [body for host, _, _, body in wires if host == f"{_MAIN}.invalid"]
    assert first["messages"][-1] == {"role": "user", "content": _OBSERVATION}
    tool, image_evidence = evidence["messages"][-2:]
    assert tool["role"] == "tool" and tool["tool_call_id"] == "capture-fixture" and image_evidence["role"] == "user"
    result = json.loads(tool["content"])
    assert result["executed"] is True and result["effect"] is False
    assert result["result"]["permission"] == "read_only" and result["result"]["target"] == _TARGET
    [committed] = result["result"]["workbench_canonical_artifacts"]
    assert committed["attachment_ref"] == capture["capture_id"]
    assert committed["artifact"] == {"artifact_ref": "artifact:" + png_sha, "sha256": png_sha,
                                     "media_type": "image/png", "size_bytes": len(_PNG)}
    assert encoded_png not in json.dumps(first) and encoded_png not in tool["content"]
    assert encoded_png not in json.dumps(later) and _CAPTION not in json.dumps(later)
    if vision_enabled:
        assert f"<image_caption>{_CAPTION}</image_caption>" in image_evidence["content"]
        assert encoded_png not in json.dumps(evidence)
        [specialist] = [body for host, _, _, body in wires if host == f"{_VISION}.invalid"]
        [message] = specialist["messages"]
        assert message["role"] == "user"
        prompt, image = message["content"]
        assert prompt["type"] == "text" and _VISION_PROMPT in prompt["text"] and image["type"] == "image_url"
        assert "tools" not in specialist and _OBSERVATION not in json.dumps(specialist)
    else:
        assert _CAPTION not in json.dumps(evidence)

    submissions = [body for action, body in relay.requests if action == "submit"]
    assert [(body["binding"]["scope"]["kind"], body["route"], body["operation"]) for body in submissions] == [
        ("interactive", {"channel_id": _MAIN, "model_id": _MODEL}, "chat")] * 3
    assert submissions[0]["snapshot_id"] == submissions[1]["snapshot_id"] != submissions[2]["snapshot_id"]
    [upload] = [body for action, body in relay.requests if action == "asset" and body["direction"] == "upload"]
    assert upload["attempt_id"] == submissions[1]["attempt_id"] and upload["data_b64"] == encoded_png
    assert (upload["header"]["sha256"], upload["header"]["mime_type"], upload["header"]["size"]) == (
        png_sha, "image/png", len(_PNG))
