from __future__ import annotations

from base64 import b64decode, b64encode
from hashlib import sha256
import json
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.tool_attachments import committed_tool_attachments, tool_attachment_inputs
from core.yichen_llm_workbench.v2.conversation_computer_use import (
    CAPTURE_ACTION, HOST_OPERATION, HOST_ROUTE, _declaration, desktop_capture_policy,
)
from core.yichen_llm_workbench.v2.contracts import ArtifactRef
from core.yichen_llm_workbench.v2.provider_media import MaterializedProviderInputs
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_PNG = b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aZ1cAAAAASUVORK5CYII=")


@pytest.mark.parametrize(("mode", "decision", "target", "lose_receipt"), [
    ("full", None, {"kind": "window", "application": "fixture.exe"}, False),
    ("auto_review", None, {"kind": "display", "display": "2"}, False),
    ("user_approval", "approve", {"kind": "display", "display": "primary"}, False),
    ("user_approval", "deny", {"kind": "window", "application": "fixture.exe"}, False),
    ("full", None, {"kind": "window", "application": "fixture.exe"}, True),
])
def test_current_direct_conversation_controls_capture_and_sends_committed_pixels(
        tmp_path, monkeypatch, mode, decision, target, lose_receipt):
    # Only the OS callback and HTTP endpoint are fixtures. Account for the real
    # owner, tool grant, package dispatch, canonical ingest, and adapter wire.
    descriptor = _declaration()[2]
    ref = descriptor.descriptor_ref
    calls, wires = [], []

    def provider(request):
        body = json.loads(request.content)
        wires.append(body)
        if len(wires) == 1:
            [published] = body["tools"]
            assert published["function"]["name"] == tool_function_name(ref)
            message = {"content": "", "tool_calls": [{"id": "read-desktop-fixture", "type": "function", "function": {
                "name": tool_function_name(ref), "arguments": json.dumps({"target": target}),
            }}]}
            finish = "tool_calls"
        else:
            message, finish = {"content": "Captured evidence handled."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    with current_kernel_fixture(tmp_path, monkeypatch, provider, sidecar_facade=True) as fixture:
        gateway = fixture.sidecar._host_gateway
        origin = gateway.request

        def native_capture(**wire):
            if wire["operation"] != HOST_OPERATION or wire["payload"].get("action") != CAPTURE_ACTION:
                return origin(**wire)
            calls.append(wire)
            if lose_receipt:
                raise SidecarHostGatewayError("sidecar.host_request_timeout")
            entry = wire["payload"]["payload"]
            return {"status": "captured", "capture_id": entry["capture_id"], "byte_length": len(_PNG),
                    "sha256": sha256(_PNG).hexdigest(), "bytes_base64": b64encode(_PNG).decode("ascii")}

        monkeypatch.setattr(gateway, "request", native_capture)
        monkeypatch.setattr(fixture.sidecar, "_interactive_tool_filter", lambda candidate: candidate == ref)
        scope = {}

        def native(operation, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {"owner_person_id": "fixture-local",
                "subject_id": "fixture-owner", "workspace_id": "fixture-workspace", "identity_epoch": "fixture-generation",
                "computer_use_capture_available": True, "operation": operation, "payload": {**scope, **payload}})
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        assert ref not in fixture.sidecar._interactive_tool_refs()
        session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                         title="Desktop fixture", permission_mode=mode)["session"]
        assert ref in fixture.sidecar._interactive_tool_refs()
        scope.update(project_id=session["project_id"], conversation_id=session["session"]["conversation_id"])
        receipt = native("llm.interactive.turn.start", request_id=uuid4().hex, text="Describe the selected fixture.")
        cursor, seen = 0, []

        def until(kind, match):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                if item := next((event["payload"] for event in seen if event["kind"] == kind and match(event["payload"])), None):
                    return item
                page = native("llm.interactive.events.read", after_sequence=cursor, wait_ms=500)
                cursor = page["next_sequence"]
                seen.extend(page["events"])
            pytest.fail(f"Missing {kind}; tail: {seen[-10:]!r}")

        if decision is not None:
            request = until("approval.requested", lambda item: item["turn_id"] == receipt["turn_id"])
            assert calls == []
            assert request["preview"]["target"] == target
            native("conversation.framework.approval.resolve", decision=decision,
                   **{key: request[key] for key in ("approval_id", "action_sha256", "permission_revision")})
        terminal = until("turn.state", lambda item: item["turn_id"] == receipt["turn_id"]
                         and item["state"] in {"completed", "failed", "interrupted", "unknown"})
        if lose_receipt:
            assert terminal["state"] == "unknown", seen[-12:]
            assert len(wires) == len(calls) == 1
            return
        assert terminal["state"] == "completed", seen[-12:]
        assert len(wires) == 2
        assert len([event for event in seen if event["kind"] == "approval.requested"]) == int(decision is not None)
        pieces = [part for message in wires[1]["messages"] if type(message.get("content")) is list
                  for part in message["content"] if part["type"] == "image_url"]
        [output] = [json.loads(message["content"]) for message in wires[1]["messages"] if message["role"] == "tool"]
        if decision == "deny":
            assert not calls and not pieces and output["executed"] is False
        else:
            [sent] = calls
            source = sent["payload"]["payload"]
            assert sent["parent_request_id"] == HOST_ROUTE and source["target"] == target
            assert {key: source["scope"][key] for key in scope} == scope and source["source_turn_id"] == receipt["turn_id"]
            [tool_row] = [event["payload"] for event in seen if event["kind"] == "tool.state"
                and event["payload"]["descriptor_ref"] == ref and event["payload"]["state"] == "completed"]
            [attempt] = [timing for event in seen if event["kind"] == "effect.state"
                for timing in event["payload"].get("timing", [])
                if timing.get("tool_effect_id") == tool_row["effect_id"] and timing.get("outcome") == "succeeded"]
            assert attempt["turn_id"] == tool_row["turn_id"] == source["source_turn_id"]
            assert source["preview_row"] == {"turn_epoch": tool_row["turn_epoch"], "attempt_id": attempt["tool_attempt_id"]}
            assert "preview_row" not in json.dumps(wires[1])
            assert output["executed"] is True and output["effect"] is False
            [image] = pieces
            assert image["image_url"]["url"] == "data:image/png;base64," + b64encode(_PNG).decode("ascii")
            assert "bytes_base64" not in json.dumps(output)
            assert output["result"]["permission"] == "read_only"
            assert output["result"]["target"] == target


def test_producer_delivers_only_committed_and_selected_mime_without_relabeling_binary():
    descriptor = _declaration()[2]
    fixed = [("read-png", "image/png", _PNG), ("read-note", "text/plain", b"tool note"),
             ("hold-note", "text/plain", b"not selected"), ("opaque", "application/x-fixture-bin", b"\xab\x01opaque")]
    artifacts, mappings, payloads = [], [], {}
    for key, mime, payload in fixed:
        digest = sha256(payload).hexdigest()
        artifact = ArtifactRef(artifact_ref="artifact:" + digest, sha256=digest, size_bytes=len(payload), media_type=mime)
        artifacts.append(artifact)
        payloads[artifact.artifact_ref] = payload
        mappings.append({"attachment_ref": key, "artifact": artifact.model_dump(mode="json")})
    result = SimpleNamespace(terminal_state="succeeded", artifacts=tuple(artifacts), content={"result": {
        "workbench_canonical_artifacts": mappings, "inline_attachment_refs": ["read-png", "read-note", "opaque"],
    }})
    followup = committed_tool_attachments(descriptor, result)
    assert followup is not None
    spec = SimpleNamespace(channel=SimpleNamespace(adapter="openai", options={}), route={"model_id": "no-vision-declaration"})
    decoded = []

    def read(artifact):
        decoded.append(artifact)
        return payloads[artifact.artifact_ref]

    def materialize(images):
        assert images == (artifacts[0],)
        assert read(images[0]) == _PNG
        return MaterializedProviderInputs(asset_ids=("inline-fixture",), required_capabilities=("vision_input",))

    media, message = tool_attachment_inputs(spec, None, followup, materialize=materialize, read_committed=read)
    assert media.asset_ids == ("inline-fixture",) and "vision_input" not in media.required_capabilities
    assert set(decoded) == {artifacts[0], artifacts[1]}
    text = json.dumps(message)
    assert "tool note" in text and "not selected" not in text and "managed file reference only" in text
    assert artifacts[-1].artifact_ref in text and "application/x-fixture-bin" in text
    assert b64encode(fixed[-1][2]).decode("ascii") not in text
    assert committed_tool_attachments(None, result) is None
    selected = result.content["result"].pop("inline_attachment_refs")
    assert committed_tool_attachments(descriptor, result) is None
    result.content["result"]["inline_attachment_refs"] = selected
    result.artifacts = tuple(artifacts[:-1])
    assert committed_tool_attachments(descriptor, result) is None


@pytest.mark.parametrize("arguments", [
    {}, {"target": {"kind": "window", "application": "C:/private/fixture.exe"}},
    {"target": {"kind": "window", "application": "fixture.exe", "hwnd": 42}},
    {"target": {"kind": "display", "display": "primary", "application": "fixture.exe"}},
    {"target": {"kind": "display", "display": "1"}, "keys": ["A"]},
])
def test_capture_policy_rejects_sources_outside_its_explicit_read_only_schema(arguments):
    assert desktop_capture_policy(_declaration()[2].descriptor_ref, arguments).disposition == "denied"
