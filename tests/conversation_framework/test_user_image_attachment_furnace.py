"""Ordinary user attachments from native selection to the provider HTTP body."""

from base64 import b64decode
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
from shutil import copytree
from time import monotonic
from urllib.parse import urlsplit
from uuid import uuid4

import httpx
from PIL import Image
import pytest

from core.beichen_hub.model_roles import ModelRoleSettings
from core.conversation_framework.native_host import ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_INVOKE, NATIVE_ROUTE
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation, VOLCENGINE_CODING_OPENAI_BASE_URL
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.beichen_hub.test_furnace_private import _mock_openai_wire, _row, _setup
from tests.beichen_hub.test_furnace_workbench_consumer import _Relay
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


ATTACH = "conversation.framework.attachment."
START = "llm.interactive.turn.start"
EVENTS = "llm.interactive.events.read"
MAIN, VISION = "ordinary-main", "ordinary-vision"
CAPTION, ANSWER = "Synthetic specialist caption.", "Synthetic main response."
LOCAL = "Local file reference only; no file bytes included: "


def image_bytes(format, color):
    with Image.new("RGB", (7, 5), color) as image, BytesIO() as output:
        image.save(output, format)
        return output.getvalue()


def image_fact(mime, data):
    return {"mime_type": mime, "size": len(data), "sha256": sha256(data).hexdigest()}


def wire_images(body):
    facts = []
    for message in body["messages"]:
        content = message.get("content")
        for part in content if isinstance(content, list) else ():
            if part["type"] == "image_url":
                assert message["role"] == "user"
                header, data = part["image_url"]["url"].split(",", 1)
                assert header.startswith("data:") and header.endswith(";base64")
                facts.append(image_fact(header[5:-7], b64decode(data, validate=True)))
    return facts


def local_references(content):
    texts = [part.get("text", "") for part in content] if isinstance(content, list) else [content]
    return [json.JSONDecoder().raw_decode(tail)[0] for text in texts for tail in text.split(LOCAL)[1:]]


@pytest.mark.parametrize("mode", ["direct", "direct_coding", "caption", "role_unreadable", "provider_rejects_image"])
def test_ordinary_images_use_the_normal_user_turn_and_furnace_wire(tmp_path, monkeypatch, request, mode):
    main = _row(MAIN, endpoint=f"https://{MAIN}.invalid/v1", operations={Operation.CHAT})
    main.models[0].provider_model = "fixture-main"
    main.models[0].capabilities = {"tool_calling"}
    if mode == "direct_coding":
        # Exercise the adapter and coding-route filter reported in the old QA candidate, with no network.
        main = main.model_copy(update={"provider_id": "volcengine", "adapter": "volcengine", "channel_role": "chat",
            "base_url": VOLCENGINE_CODING_OPENAI_BASE_URL, "options": {"api_variant": "openai_chat_completions"}})
        main.models[0].provider_model = "ark-code-latest"
    vision = _row(VISION, endpoint=f"https://{VISION}.invalid/v1", operations={Operation.IMAGE_UNDERSTANDING})
    vision.channel_role = "vision"
    vision.models[0].provider_model = "fixture-vision"
    channels = (main, vision)
    main_url, vision_url = (urlsplit(row.base_url) for row in channels)
    role_path = tmp_path / "roles.json"
    role = ModelRoleSettings(role_path, lambda: [
        {"channel_id": row.channel_id, "model_id": "m", "operations": sorted(row.models[0].operations), "selectable": True}
        for row in channels])
    role.update({"roles": {"vision": {"enabled": mode == "caption", "channel_id": VISION, "model_id": "m",
                                      "caption_prompt": "Synthetic image only."}}})
    if mode == "role_unreadable":
        role_path.write_text("{", encoding="utf-8")
        assert role.get()["roles"]["vision"] is None
        assert role.get(for_chat_images=True)["vision_binding_problem"] == "settings_unreadable"

    wires = []

    def provider(http_request):
        host, path, body = http_request.url.host, http_request.url.path, json.loads(http_request.content)
        assert (host, path, body["model"]) in {
            (target.hostname, target.path + "/chat/completions", row.models[0].provider_model)
            for target, row in zip((main_url, vision_url), channels, strict=True)}
        rejected = mode == "provider_rejects_image" and host == main_url.hostname and bool(wire_images(body))
        wires.append((host, path, body, 400 if rejected else 200))
        if rejected:
            return httpx.Response(400, json={"error": {"message": "Fixture provider does not accept image_url."}})
        text = CAPTION if host == vision_url.hostname else ANSWER
        return httpx.Response(200, json={"choices": [{"message": {"content": text}, "finish_reason": "stop"}]})

    _mock_openai_wire(monkeypatch, provider)
    owner, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, channels, stub=False,
        read_model_roles=lambda: role.get(for_chat_images=True))
    request.addfinalizer(gateway.stop)
    request.addfinalizer(owner.close)
    relay = _Relay(owner, checkpoint)
    host_gateway = SidecarHostGateway()
    original_request = host_gateway.request
    identity = dict(owner_person_id="person-id", subject_id="ordinary-user", workspace_id="fixture", identity_epoch="epoch-1")
    pending_selections = []

    def host_request(*, parent_request_id, operation, payload, timeout_seconds):
        if operation.startswith("host.furnace."):
            return relay.request(parent_request_id=parent_request_id, operation=operation, payload=payload, timeout_seconds=timeout_seconds)
        if operation != NATIVE_CALLBACK or payload.get("action") != "attachment.select":
            return original_request(parent_request_id=parent_request_id, operation=operation, payload=payload, timeout_seconds=timeout_seconds)
        parent, fields, response = pending_selections.pop(0)
        assert parent_request_id == parent
        assert payload == {**identity, "action": "attachment.select", "payload": fields}
        return response

    monkeypatch.setattr(host_gateway, "request", host_request)
    repo, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(repo / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"), channel_permit_root=str(tmp_path / "channel-permits"))
    search = BeichenSearchChannels(roots.search_channel_config)
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host_gateway)
    runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
        **channel_safety_projection(core.config_store.load_registered_channels()),
        **search.safety_projection(search.read_configuration())})

    def dispatch(operation, payload):
        reply = _call(runtime, operation, payload)
        assert reply.failure is None, (operation, reply.failure, relay.errors)
        return reply.completed

    def native(operation, **payload):
        return dispatch(NATIVE_INVOKE, {**identity, "operation": operation, "payload": payload})

    def add(name, data, source="picker"):
        path = tmp_path / ("staged-image.bin" if source == "clipboard" else name)
        path.write_bytes(data)
        req = {**scope, "request_id": uuid4().hex, "limit": 1}
        fields = {**scope, "limit": 1}
        parent = ATTACHMENT_PICKER_ROUTE if source == "picker" else NATIVE_ROUTE
        response = {"paths": [str(path)]}
        if source != "picker":
            # This is the Tauri-authenticated callback boundary, not HTML drop, OS paste, or picker automation.
            req["shortcut_ref"] = uuid4().hex
            fields.update(shortcut_ref=req["shortcut_ref"], request_id=req["request_id"])
        if source == "clipboard":
            response["clipboard_name"] = name
        pending_selections.append((parent, fields, response))
        selection = native(ATTACH + "select", **req)
        assert selection["status"] == "selected" and selection["request_id"] == req["request_id"]
        [item] = selection["items"]
        receipt = native(ATTACH + "add", **scope, request_id=uuid4().hex, selection_ref=item["selection_ref"])
        registered = receipt["attachment"]
        assert registered == {"id": receipt["request_id"], "name": name, "size": len(data), "kind": "copy"}
        visible = native(ATTACH + "preview", **scope, attachment_id=registered["id"])
        assert not visible["truncated"] and b64decode(visible["bytes_base64"], validate=True) == data
        return registered["id"]

    def turn(action, ids, text, *, cursor=0, state="completed"):
        receipt = native("llm.interactive.turn." + action, **scope, request_id=uuid4().hex, text=text,
                         model_option_ref=model, attachment_ids=ids)
        assert (receipt["action"], receipt["attachment_ids"], receipt["model_option_ref"]) == (action, ids, model)
        events, terminal, deadline = [], [], monotonic() + 12
        while monotonic() < deadline:
            page = native(EVENTS, **scope, after_sequence=cursor, wait_ms=1000, limit=100)
            assert not page["tail_incomplete"]
            cursor = page["next_sequence"]
            events += page["events"]
            terminal = [row["payload"] for row in events if row["kind"] == "turn.state" and row["payload"].get("state")
                        in {"completed", "failed", "unknown", "interrupted"} and row["payload"].get("turn_id") == receipt["turn_id"]]
            if terminal:
                break
        [end] = terminal
        assert (end["turn_epoch"], end["state"]) == (receipt["turn_epoch"], state), (end, relay.errors)
        [user] = [row["payload"] for row in events if row["kind"] == "item.completed" and row["payload"]["item_type"] == "user_message"
                  and row["payload"]["turn_id"] == receipt["turn_id"]]
        assert user["attachment_ids"] == ids and user["item_id"] == receipt.get("entry_id", receipt["request_id"])
        if action == "queue":
            assert native("llm.interactive.queue.receipt", **scope, request_id=receipt["request_id"]) == {"receipt": receipt}
            assert any(row["kind"] == "queue.state" and row["payload"].get("activated") == {
                key: receipt[key] for key in ("turn_id", "turn_epoch")} for row in events)
        else:
            [committed] = [row["payload"] for row in events if row["kind"] == "turn.command"
                           and row["payload"].get("request_id") == receipt["request_id"]]
            assert committed["attachment_ids"] == ids and committed["turn_epoch"] == receipt["turn_epoch"]
        if state == "completed":
            assert any(row["kind"] == "item.completed" and row["payload"].get("text") == ANSWER for row in events)
        return cursor, {"action": action, "request_id": receipt["request_id"], "turn_id": receipt["turn_id"],
                        "turn_epoch": receipt["turn_epoch"], "attachment_ids": ids, "state": state, "code": end.get("code")}

    try:
        runtime.start()
        monkeypatch.setattr(checkpoint, "request", lambda *, payload, **_: runtime.check_furnace_effect(payload))
        model = provider_model_option_ref(MAIN, "m")
        settings = dispatch("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        assert dispatch("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": settings["settings"]["settings_revision"], "caller_idempotency_key": "ordinary-image-fixture",
            "patch": {"default_main_model_ref": model}})["disposition"] == "applied"
        session = native("conversation.framework.session.create", project_id=None, mutation_id=uuid4().hex,
                         title="Empty fixture conversation", permission_mode="user_approval")["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        no_turns = native(EVENTS, **scope)
        assert not no_turns["events"]

        png, jpeg, dropped_png = (image_bytes("PNG", "blue"), image_bytes("JPEG", "gold"), image_bytes("PNG", "red"))
        png_fact, jpeg_fact = image_fact("image/png", png), image_fact("image/jpeg", jpeg)
        dropped_fact = image_fact("image/png", dropped_png)
        first_ids = [add("selected.png", png), add("clipboard.jpg", jpeg, source="clipboard")]
        denied = _call(runtime, NATIVE_INVOKE, {**identity, "operation": START, "payload": {
            **scope, "request_id": uuid4().hex, "text": "", "attachment_ids": [uuid4().hex]}})
        assert denied.completed is None and denied.failure == ("llm.interactive.attachment_unavailable", False)
        assert native(EVENTS, **scope) == no_turns and not wires

        state = "failed" if mode == "provider_rejects_image" else "completed"
        cursor, first = turn("start", first_ids, "", state=state)
        first_wires = len(wires)
        assert first_wires == (3 if mode == "caption" else 1)
        assert first["code"] == ("llm.provider_response_failed" if mode == "provider_rejects_image" else None)
        turns, expected_uploads = [first], [[png_fact, jpeg_fact]]
        local = []
        if mode != "provider_rejects_image":
            doc = b"Synthetic small document text."
            bad = b"Not actually a PNG."
            dropped = add("dropped.png", dropped_png, source="drop")
            local_ids = [add("local.txt", doc), add("bad.png", bad), add("extensionless-image", png)]
            _, following = turn("queue", [dropped, *local_ids], "Current image.", cursor=cursor)
            turns.append(following)
            expected_uploads.append([dropped_fact])
            following_wire = wires[-1][2]
            local = local_references(following_wire["messages"][-1]["content"])
            assert [(entry["material_ref"], entry["original_not_sent"]) for entry in local] == [
                ("attachment:" + local_ids[1], "invalid_image_or_decode_limit"),
                ("attachment:" + local_ids[2], "owner_kept_local")]
            assert local[0]["local_read_unavailable"] == "no_local_image_recognizer_in_this_conversation"
            assert local[1]["media_type"] == "application/octet-stream"
            assert doc.decode() in json.dumps(following_wire) and bad.decode() not in json.dumps(following_wire)
            assert all(marker not in wire_images(following_wire) for marker in (png_fact, jpeg_fact))
    finally:
        runtime.stop()

    assert not pending_selections
    submissions = [body for action, body in relay.requests if action == "submit"]
    assert len(submissions) == len(turns)
    for submitted, originals in zip(submissions, expected_uploads, strict=True):
        binding = submitted["binding"]["scope"]
        assert binding["kind"] == "interactive" and binding["parent_id"] == scope["conversation_id"]
        assert submitted["route"] == {"channel_id": MAIN, "model_id": "m"} and submitted["operation"] == "chat"
        assert submitted["input"]["messages"][-1]["role"] == "user"
        uploads = [body for action, body in relay.requests if action == "asset" and body["direction"] == "upload"
                   and body["header"]["media_type"] == "image" and body["attempt_id"] == submitted["attempt_id"]]
        assert len(uploads) == len(originals)
        by_digest = {fact["sha256"]: fact for fact in originals}
        for upload in uploads:
            expected = by_digest.pop(upload["header"]["sha256"])
            assert {key: upload["header"][key] for key in expected} == expected
            assert image_fact(expected["mime_type"], b64decode(upload["data_b64"], validate=True)) == expected

    recipients = [host for host, _, _, _ in wires]
    main_host, vision_host = main_url.hostname, vision_url.hostname
    if mode == "caption":
        assert recipients == [vision_host, vision_host, main_host, vision_host, main_host]
        for host, _, body, _ in wires:
            if host == vision_host:
                assert len(body["messages"]) == 1 and len(wire_images(body)) == 1 and not body.get("tools")
                assert "Current image." not in json.dumps(body) and not local_references(body["messages"][0]["content"])
            else:
                assert not wire_images(body) and "<image_caption>" + CAPTION in json.dumps(body)
        assert [fact for _, _, body, _ in wires for fact in wire_images(body)] == [fact for turn_images in expected_uploads for fact in turn_images]
    elif mode == "role_unreadable":
        assert recipients == [main_host] * len(turns)
        assert all(not wire_images(body) and "Image description unavailable" in json.dumps(body) for _, _, body, _ in wires)
    else:
        assert recipients == [main_host] * len(turns)
        assert [wire_images({"messages": [body["messages"][-1]]}) for _, _, body, _ in wires] == expected_uploads
        assert all(CAPTION not in json.dumps(body) for _, _, body, _ in wires)
    assert [status for _, _, _, status in wires] == ([400] if mode == "provider_rejects_image" else [200] * len(wires))

    if directory := os.environ.get("YICHEN_ARTIFACT_EVIDENCE"):
        evidence = {"mode": mode, "main_has_registered_vision": False, "conversation_id": scope["conversation_id"],
            "vision_binding_problem": role.get(for_chat_images=True).get("vision_binding_problem"),
            "simulated_boundaries": ["Tauri file/paste/drop callbacks", "Furnace host relay", "provider HTTP"],
            "turns": turns, "local_references": local,
            "furnace_attempts": [{"attempt_id": body["attempt_id"], "snapshot_id": body["snapshot_id"],
                "parent_id": body["binding"]["scope"]["parent_id"], "uploaded_images": images}
                for body, images in zip(submissions, expected_uploads, strict=True)],
            "http": [{"host": host, "path": path, "model": body["model"], "status": status, "images": wire_images(body)}
                     for host, path, body, status in wires]}
        (Path(directory) / f"ordinary-workbench-image-{mode}.json").write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
