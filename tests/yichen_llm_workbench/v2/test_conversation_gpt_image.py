"""A native Workbench approval and attachment round trip, with only vendors replaced."""

from base64 import b64decode
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
from random import Random
from shutil import copytree

import httpx
from PIL import Image
import pytest

from core.shared import official_cli_image
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.search_channels import BeichenSearchChannels
from core.shared.official_cli_wire import CLI_IMAGE_SCOPE
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.conversation_gpt_image import _declaration, gpt_image_policy
from core.yichen_llm_workbench.v2.furnace_client import FurnaceCliResult, FurnaceSnapshot, FurnaceTransport
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.beichen_hub.test_furnace_private import _mock_openai_wire, _row, _setup
from tests.beichen_hub.test_furnace_workbench_consumer import _Relay

from .test_interactive_queue_promotion import _id, _turn, _watch
from .test_sidecar_runtime import _call


@pytest.mark.parametrize("args", [{}, {"prompt": "  "}, {"prompt": "a\0b"}, {"prompt": "\u96ea" * 1366},
                                {"prompt": "draw a pear", "path": "private.png"}])
def test_drawing_rejects_non_prompt_inputs_before_approval(args):
    assert gpt_image_policy(args).disposition == "denied"


def test_drawing_revocation_after_binding_stops_before_submit():
    class Gateway:
        def request(self, **request):
            pytest.fail(f"drawing must not dispatch {request['operation']} after losing authority")

    client = FurnaceTransport(Gateway())
    snapshot = FurnaceSnapshot("snapshot-a", 1, CLI_IMAGE_SCOPE, "image-a", "conversation-a")
    assert client.run_cli_image(snapshot, "attempt-a", "Draw a pear.", current=lambda: False) == FurnaceCliResult(
        "failed", "external_cli_not_started")


def test_drawing_native_approval_furnace_bytes_and_owned_delivery(tmp_path, monkeypatch):
    descriptor_ref = _declaration()[2].descriptor_ref
    function_name = tool_function_name(descriptor_ref)
    assert function_name == "wb_63db41922c09249013eb2e885a31ac0a"
    wires, produced, checkpoints = [], [], []
    expected_prompt = "Draw a blue bicycle on a snowy path."
    target = BytesIO()
    with Image.frombytes("RGB", (360, 360), Random(7).randbytes(360 * 360 * 3)) as image:
        image.save(target, format="PNG")
    png = target.getvalue()   # More than one bounded Furnace chunk.
    digest = sha256(png).hexdigest()
    mode = "normal"
    lost_submit_receipt = False

    def mock_provider(request):
        body = json.loads(request.content)
        wires.append(body)
        last = body["messages"][-1]
        if last["role"] == "tool":
            message = {"content": "Fixture final without a link or an image reference."}
            reason = "stop"
        else:
            [tool] = [row["function"] for row in body["tools"] if row["function"]["name"] == function_name]
            assert "gpt_image_generate" in tool["description"] and list(tool["parameters"]["properties"]) == ["prompt"]
            message = {"tool_calls": [{"type": "function", "id": "drawing", "function": {
                "name": function_name, "arguments": json.dumps({"prompt": expected_prompt}),
            }}]}
            reason = "tool_calls"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})

    _mock_openai_wire(monkeypatch, mock_provider)
    channel = _row("openai", model="fixture-main", operations={Operation.CHAT}).model_copy(update={"channel_role": "chat"})
    owner, core, llm, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    cli = type("EnabledCodexOnly", (), {"enabled_options": lambda self: {"codex": "Codex"}})()
    owner._official_cli = cli

    def generate(service, prompt, *, cancelled):
        assert service is cli and not cancelled()
        produced.append(prompt)
        return png

    monkeypatch.setattr(official_cli_image, "generate_codex_image", generate)
    relay = _Relay(owner, checkpoint)

    def relay_frame(**kwargs):
        nonlocal lost_submit_receipt
        if kwargs["parent_request_id"] != "workbench-native-furnace":
            return {"state": "unavailable"}
        reply = relay.request(**kwargs)
        is_drawing = kwargs["payload"]["scope"]["kind"] == CLI_IMAGE_SCOPE
        if is_drawing and kwargs["operation"] == "host.furnace.submit" and mode == "lose_submit" and not lost_submit_receipt:
            lost_submit_receipt = True
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        if is_drawing and kwargs["operation"] == "host.furnace.asset" and mode == "corrupt_bytes":
            reply["data_b64"] = ("A" if reply["data_b64"][0] != "A" else "B") + reply["data_b64"][1:]
        return reply

    host = SidecarHostGateway()
    monkeypatch.setattr(host, "request", relay_frame)
    source, resources = Path(__file__).resolve().parents[3], tmp_path / "resources"
    for relative in ("core/yichen_llm_workbench/config", "tool_packages/browser.service", "tool_packages/beichen.target",
                     "tool_packages/resource_index.structure"):
        copytree(source / relative, resources / relative)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root), search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host)
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})

    def check(*, payload, **_):
        result = runtime.check_furnace_effect(payload)
        if payload["binding"]["scope"]["kind"] == CLI_IMAGE_SCOPE:
            checkpoints.append((payload["attempt_id"], result))
        return result

    monkeypatch.setattr(checkpoint, "request", check)

    def call(op, /, **payload):
        response = _call(runtime, op, payload)
        assert response.failure is None, (response.failure, relay.errors)
        return response.completed

    def native(op, /, **payload):
        return call(NATIVE_INVOKE, owner_person_id="person-id", subject_id="drawing-test-owner",
            workspace_id="drawing-workspace", identity_epoch="fixture-session", operation=op, payload=payload)

    def test_session(decision, terminal):
        before = len(produced)
        row = native("conversation.framework.session.create", mutation_id=_id(), project_id=None,
            title="Drawing fixture", permission_mode="full")["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

        def private(op, /, **payload):
            return native("llm.interactive." + op, **scope, **payload)

        turn = private("turn.start", request_id=_id(), text="Please draw it. Do not send this user sentence to Codex.")
        waiting = _watch(private, turn, ("waiting_approval",))
        [approval] = [event["payload"] for event in waiting if event["kind"] == "approval.requested"]
        assert approval["mode"] == "user_approval" and approval["preview"]["prompt"] == expected_prompt
        assert len(produced) == before
        native("conversation.framework.approval.resolve", **scope, decision=decision,
               **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")})
        events = _watch(private, turn, (terminal,))
        assert len(produced) == before + (decision == "approve")
        [final] = [item for item in events if item["kind"] == "turn.state" and item["payload"]["state"] == terminal]
        return scope, final, events

    try:
        runtime.start()
        controls = call("llm.control.snapshot", operation="llm.control.snapshot", schema_version="2.0")
        assert call("llm.control.apply", operation="llm.control.apply", schema_version="2.0",
            expected_settings_revision=controls["settings"]["settings_revision"], caller_idempotency_key="drawing-test-model",
            patch={"default_main_model_ref": provider_model_option_ref("openai", "fixture-main")})["disposition"] == "applied"

        denied, _, _ = test_session("deny", "completed")
        assert not any(wire["binding"]["scope"]["kind"] == CLI_IMAGE_SCOPE for _, wire in relay.requests)
        assert not native("conversation.framework.attachment.list", **denied)["attachments"]

        mode = "lose_submit"
        approved, final, events = test_session("approve", "completed")
        assert lost_submit_receipt and produced == [expected_prompt]
        assert [e["payload"]["status"] for e in events if e["kind"] == "approval.resolved"] == ["approved", "consumed"]
        anchor = {**_turn(final["payload"]), "terminal_event_id": final["event_id"],
                  "item_id": final["payload"]["final_item_id"]}
        [delivery] = native("conversation.framework.attachment.list", **approved, delivery_anchors=[anchor])["deliveries"]
        [entry] = delivery["attachments"]
        assert entry == {"id": entry["id"], "kind": "copy", "name": "gpt-image.png", "size": len(png),
                         "width": 360, "height": 360, "media_ref": f"artifact:{digest}"}
        preview = native("conversation.framework.attachment.visual_preview", **approved, attachment_id=entry["id"], offset=0)
        assert preview["sha256"] == digest and b64decode(preview["bytes_base64"]) == png
        assert native("conversation.framework.attachment.list", **denied, delivery_anchors=[anchor]) == {"deliveries": []}
        assert "image_url" not in json.dumps(wires) and "bytes_base64" not in json.dumps(wires)

        mode = "corrupt_bytes"
        corrupted, _, _ = test_session("approve", "unknown")
        assert not native("conversation.framework.attachment.list", **corrupted)["attachments"]
        drawing_frames = [(action, wire) for action, wire in relay.requests if wire["binding"]["scope"]["kind"] == CLI_IMAGE_SCOPE]
        submits = [wire for action, wire in drawing_frames if action == "submit"]
        assert [wire["prompt"] for wire in submits] == [expected_prompt, expected_prompt]
        assert all(wire.keys() == {"version", "binding", "snapshot_id", "attempt_id", "prompt"} for wire in submits)
        for body in submits:
            assert (body["attempt_id"], {"allowed": True}) in checkpoints
            assert [wire["offset"] for action, wire in drawing_frames if action == "asset"
                    and wire["attempt_id"] == body["attempt_id"]] == [0, 256 * 1024]
        assert len([1 for action, _ in drawing_frames if action == "release"]) == 2 and owner._cli_png_bytes == 0
    finally:
        runtime.stop()
        owner.close()
        llm.stop()
