"""Ordinary authenticated OneBot ingress with synthetic QQ and loopback HTTP fixtures."""

from __future__ import annotations

import asyncio
from base64 import b64encode
import io
import json
import os
import socket
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread, local
from time import monotonic

import httpx
from PIL import Image

from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from core.beichen_hub.connectors import OneBotReverseWebSocketServer
from core.beichen_hub.contracts import (
    AttachmentContentPart, EventType, HubRunStatus, InteractionKind, InteractionResponsePayload, new_wait_id,
)
from core.beichen_hub.multimedia_toolkit import sources
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.prompting.model_media import admitted_media_part
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    SidecarApplicationRuntime,
)
from core.llm_core import LLMRoute, Operation
from tests.beichen_hub.test_napcat_reply_ingress import PEER, Socket, activate, event, ok, quote_data, reply, seg, text
from tests.beichen_hub.test_native_media_qa023 import frozen_test_routes
from tests.beichen_hub.test_ordinary_conversation_image_wire import _images, _references, _request_history_image, _texts
from tests.beichen_hub.test_sidecar_application import _TrustedActivityHostGateway, resource_fixture


CDN = "https://multimedia.nt.qq.com.cn"
THIRD_PARTY = "https://untrusted-image.invalid/cannot-fetch.png?opaque=must-not-leak"
MODEL = "qq-test-main-with-no-vision-flag"
RESPONSE = "Synthetic main acknowledgement; no model inference"
VISION_MODEL = "qq-test-specialist"
CAPTION = "Synthetic vision description; no model inference"
RECALL_JPEG = "Read the earlier JPEG in this chat without a QQ quote."


def _picture(format_name: str) -> bytes:
    output = io.BytesIO()
    with Image.new("RGB", (9, 5), (19, 129, 209)) as image:
        if format_name == "JPEG":
            exif = Image.Exif()
            exif[274] = 6
            image.save(output, format_name, exif=exif)
        else:
            image.save(output, format_name)
    return output.getvalue()


def test_qq_current_and_verified_reply_images_reach_one_admitted_model_route(tmp_path, monkeypatch):
    png = _picture("PNG")
    jpeg = _picture("JPEG")
    invalid = b"not an image despite the filename"
    cdn_bodies = {path: png for path in ("/dec09-current", "/dec09-denied", "/dec09-passive", "/dec09-blocked")}
    cdn_bodies["/dec09-invalid"] = invalid
    received = []
    source_reads = []
    selected_history = []

    class Loopback(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def send_body(self, body, content_type):
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            assert self.headers["accept-encoding"] == "identity"
            source_reads.append(self.path)
            self.send_body(cdn_bodies[self.path], "application/octet-stream")

        def do_POST(self):
            assert self.path in {"/main/v1/chat/completions", "/vision/v1/chat/completions"}
            received.append((self.path, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
            if self.path.startswith("/main/") and len(selected_history) < 2 and RECALL_JPEG in _texts(received[-1][1]):
                selected_history.append(True)
                self.send_body(json.dumps(_request_history_image(received[-1][1], "image/jpeg")).encode(),
                               "application/json")
                return
            content = CAPTION if self.path.startswith("/vision/") else RESPONSE
            self.send_body(json.dumps({
                "choices": [{"message": {"content": content}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
            }).encode("ascii"), "application/json")

    with ThreadingHTTPServer(("127.0.0.1", 0), Loopback) as listener:
        endpoint = listener.server_address
        original_connect, original_socketpair = socket.socket.connect, socket.socketpair
        pair_state = local()

        def socketpair(*args, **kwargs):
            pair_state.active = True
            try:
                return original_socketpair(*args, **kwargs)
            finally:
                pair_state.active = False

        def connect(sock, target):
            # Windows asyncio self-pipes also use a private loopback socket pair.
            assert target == endpoint or getattr(pair_state, "active", False) and target[0] == "127.0.0.1"
            return original_connect(sock, target)

        def resolve_fixture_only(url):
            parsed = httpx.URL(url)
            assert str(url) == CDN + parsed.path and parsed.path in cdn_bodies
            return parsed.copy_with(scheme="http", port=endpoint[1]), ("127.0.0.1",)

        def attach_fixture_socket(server, *, submit_event, get_run):
            # Use the regular production caller, without a LAN listener or an outbound worker.
            server._submit_event = server._connector_ingress_submitter or submit_event

        monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
        monkeypatch.setenv("no_proxy", "127.0.0.1,localhost")
        monkeypatch.setenv("YICHEN_LLM_OPENAI_DEC09_QQ_FIXTURE_KEY", "synthetic-loopback-only")
        monkeypatch.setattr(socket.socket, "connect", connect)
        monkeypatch.setattr(socket, "socketpair", socketpair)
        monkeypatch.setattr(sources, "_resolve_public_url", resolve_fixture_only)
        monkeypatch.setattr(OneBotReverseWebSocketServer, "start", attach_fixture_socket)
        worker = Thread(target=listener.serve_forever, daemon=True)
        worker.start()
        try:
            asyncio.run(_exercise_ingress(tmp_path, endpoint[1], received, source_reads, png, jpeg, invalid))
        finally:
            listener.shutdown()
            worker.join(5)
            assert not worker.is_alive()


class _QQHostGateway(_TrustedActivityHostGateway):
    def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
        if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
            assert payload["source_adapter"] == "napcat.qq.main"
            assert payload["session_id"] == f"qq:private:{payload['actor_external_id']}"
            assert "cognition_channel_path" in payload
            return {"authority_token": sha256(payload["event_id"].encode()).hexdigest(), "expires_in_seconds": 30,
                    "history_owner_scope": {"owner_id": "qq-test-owner", "workspace_id": "qq-test-workspace"}}
        if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
            return {"bound": True}
        if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
            return {"released": True}
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            assert payload["authority_token"] and payload["run_id"]
            operation, payload = payload["operation"], payload["payload"]
        if operation in {"beichen.activity.publish", "beichen.conversation.live_publish"}:
            return {"accepted": True}
        return super().request(parent_request_id=parent_request_id, operation=operation, payload=payload,
                               timeout_seconds=timeout_seconds)


async def _exercise_ingress(tmp_path, port, received, source_reads, png, jpeg, invalid):
    resources = resource_fixture(tmp_path / "resources")
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resources))
    channels_path = resources / "core/llm_core/config/channels.json"
    config = json.loads(channels_path.read_text(encoding="utf-8"))
    config["channels"] = [
        {"channel_id": f"dec09-qq-{slug}", "provider_id": "openai", "adapter": "openai", "enabled": True,
         "base_url": f"http://127.0.0.1:{port}/{slug}/v1", "auth_kind": "bearer", "max_concurrent": 1,
         "credential_ref": "env:YICHEN_LLM_OPENAI_DEC09_QQ_FIXTURE_KEY", "channel_role": role,
         "models": [{"model_id": "fixture", "provider_model": model, "operations": [operation],
                     "capabilities": [capability]}]}
        for slug, model, role, operation, capability in (
            ("main", MODEL, "chat", "chat", "tool_calling"),
            ("vision", VISION_MODEL, "vision", "image_understanding", "vision_input"),
        )
    ]
    channels_path.write_text(json.dumps(config), encoding="utf-8")
    role_path = roots.data_root / "runtime_state/beichen_hub/native_frontend.json"
    role_path.parent.mkdir(parents=True)
    role_path.write_text(json.dumps({"schema_version": "1.0", "roles": {
        "primary_chat": {"enabled": True, "channel_id": "dec09-qq-main", "model_id": "fixture"},
    }}), encoding="utf-8")
    export_root = tmp_path / "napcat-allowed-fixture"
    export_root.mkdir()
    jpeg_path = export_root / "blob.image"
    jpeg_path.write_bytes(jpeg)
    png_path = export_root / "second.image"
    png_path.write_bytes(png)

    sidecar = SidecarApplicationRuntime(roots)
    try:
        sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
        sidecar.bind_native_owner_person("qq-test-owner")
        sidecar.start(host_gateway=_QQHostGateway())
        sidecar.grant_bootstrap_effects("1" * 64)
        app = sidecar.application
        assert app is not None and app.xingshi_graph.notebook_available
        bridge = sidecar.yichen_bridge
        assert bridge is not None
        bridge.install_connector_ingress("synthetic-onebot-connector-parent")
        _configure_qq(app, {"media": {"image_allowed_roots": [str(export_root)]}})
        server = app.onebot_server
        original_submit = server._submit_event
        assert original_submit is not None and server._ingress_repository is not None
        submitted = []
        failures = []
        original_error = server._record_error

        def capture_submit(inbound, **kwargs):
            result = original_submit(inbound, **kwargs)
            submitted.append(result)
            return result

        def capture_error(name, payload, *, run_id=None):
            failures.append((name, payload))
            original_error(name, payload, run_id=run_id)

        server._submit_event = capture_submit
        server._record_error = capture_error
        server._loop = asyncio.get_running_loop()
        server._ingress_queue = asyncio.Queue()
        base_id = 782900
        jpeg_segment = seg("image", file="named-like-qq.image", file_size=len(jpeg))
        png_segment = seg("image", file="second.image", file_size=len(png))
        prior_text_marker = "qq-scope-inkstone-7593"
        jpeg_event = event(text(prior_text_marker), jpeg_segment, message_id=base_id + 2)
        multi_event = event(jpeg_segment, text("two originals"), png_segment, message_id=base_id + 13)
        nested_target = event(text("quote a bundle only as a reference"), seg("forward", id="nested-forward"),
                              reply(str(base_id + 2)), message_id=base_id + 20)
        foreign_target = event(jpeg_segment, user_id=PEER + 1, message_id=base_id + 21)
        get_msg = {item["message_id"]: item for item in (jpeg_event, multi_event, nested_target, foreign_target)}

        def export_image(request):
            attachment, size = {"named-like-qq.image": (jpeg_path, len(jpeg)), "second.image": (png_path, len(png))}[
                request["params"]["file"]
            ]
            return ok({"file": str(attachment), "file_size": size})

        document = b"QQ_WIRE_DOCUMENT_CONTENT_FOR_THIS_TURN_ONLY"
        sock = Socket(server, {"send_private_msg": lambda _: ok({"message_id": base_id + 1000}),
                               "get_image": export_image, "get_file": lambda _: ok({"base64": b64encode(document).decode()}),
                               "get_msg": lambda request: ok(get_msg[request["params"]["message_id"]])})
        activate(server, sock)
        evidence = {"source": "production OneBot JSON + durable ingress + connector host bridge + Run + OpenAI HTTP adapter",
                    "replacement": "QQ image HTTPS resolution/socket receipt and the model HTTP server; synthetic only",
                    "main_declared_vision_input": False, "cases": {}}
        run_ids, event_ids, roots_by_case = set(), set(), {}

        async def run_case(name, raw, *, calls_model=True, vision_count=0, recall=False):
            before = len(submitted), len(received), len(source_reads), len(sock.actions), len(failures)
            assert isinstance(raw["message_id"], int)
            await server._handle_message(sock, json.dumps(raw))
            await server._drain_durable_ingress(sock)
            assert len(submitted) == before[0] + 1, f"{name}: {json.dumps(failures[before[4]:])}"
            result = submitted[-1]
            assert result.accepted and not result.duplicate, (name, result)
            assert result.event_id not in event_ids
            event_ids.add(result.event_id)
            record = app.runtime.get_run_record(result.run_id)
            root, trigger = record.root_event, record.trigger_event
            roots_by_case[name] = root
            assert root.event_id == result.event_id and root.source.external_event_id == str(raw["message_id"])
            assert root.source.adapter == "napcat.qq.main" and root.actor.external_id == str(raw["user_id"])
            assert (root.execution is not None) == calls_model
            assert trigger.event_id == root.event_id
            assert result.run_id not in run_ids
            run_ids.add(result.run_id)
            deadline = monotonic() + 10
            while (state := app.runtime.get_run(result.run_id)).finished_at is None and monotonic() < deadline:
                await asyncio.sleep(0.05)
            assert state.status == HubRunStatus.COMPLETED, (name, state, server.health())
            calls = received[before[1]:]
            specialists = []
            if calls_model:
                main_calls = [body for path, body in calls if path.startswith("/main/")]
                if recall:
                    discovery, first, wire = main_calls
                    assert not list(_images(discovery)) and not list(_images(first))
                    assert list(_images(wire)) == [("image/jpeg", jpeg)]
                else:
                    [wire] = main_calls
                specialists = [body for path, body in calls if path.startswith("/vision/")]
                assert wire["model"] == MODEL
                assert len(specialists) == vision_count and all(body["model"] == VISION_MODEL for body in specialists)
                for _, body in calls:
                    assert CDN not in json.dumps(body) and THIRD_PARTY not in json.dumps(body)
            else:
                assert not calls
                wire = None
            summary = []
            for part in root.payload.content:
                if isinstance(part, AttachmentContentPart):
                    attachment = part.attachment
                    locator, = attachment.locators
                    data_hash = None
                    if locator.kind.value == "local_path":
                        materialized = Path(locator.value)
                        assert materialized.is_relative_to(app.llm_core_runtime.artifacts.artifact_dir)
                        data_hash = sha256(materialized.read_bytes()).hexdigest()
                    summary.append({"locator": locator.kind.value, "mime": attachment.mime_type, "sha256": data_hash})
            prompt = _texts(wire) if wire else ""
            evidence["cases"][name] = {
                "qq_message_id": raw["message_id"], "run_id": result.run_id, "root": root.event_id,
                "trigger": trigger.event_id, "scheduled": result.scheduled,
                "received_model_http": wire is not None, "images": [
                    {"mime": mime, "bytes": len(data), "sha256": sha256(data).hexdigest()}
                    for mime, data in (_images(wire) if wire else [])],
                "vision_images": [{"mime": mime, "bytes": len(data), "sha256": sha256(data).hexdigest()}
                                  for body in specialists for mime, data in _images(body)],
                "root_attachments": summary, "cdn_reads": source_reads[before[2]:],
                "onebot_actions": [action for action, _ in sock.actions[before[3]:]],
                "wire_references": _references(prompt), "quoted_attachment_reference": "BEICHEN_QUOTED_ATTACHMENT" in prompt,
                "reply_readiness": [{key: quote.get(key) for key in ("reference_id", "status", "reason")}
                                    for quote in quote_data(root)],
                "attachment_errors": [{"event": code, "reason": payload.get("reason")}
                                      for code, payload in failures[before[4]:]],
            }
            return wire, specialists

        cdn, _ = await run_case("current-cdn-png", event(message_id=base_id + 1, message=(
            f"ordinary CQ picture [CQ:image,file=photo.image,url={CDN}/dec09-current,file_size={len(png)}]")))
        [delivery] = server._claim_responses(adapter="napcat.qq.main",
            instance_id=server._connector.runtime_instance_id, consumer_id=server._consumer_id, limit=1,
            lease_seconds=server._response_lease_seconds)
        await server._deliver_response(sock, delivery)
        assert any(action == "send_private_msg" and RESPONSE in json.dumps(params)
                   for action, params in sock.actions)
        from_action, _ = await run_case("current-onebot-jpeg", jpeg_event)
        qq_reply = event(reply(str(base_id + 2)), text("quote the earlier image"), message_id=base_id + 3)
        quoted, _ = await run_case("quote-previous-jpeg", qq_reply)
        before_duplicate = len(submitted), len(received), len(source_reads), len(sock.actions)
        await server._handle_message(sock, json.dumps(qq_reply))
        await server._drain_durable_ingress(sock)
        assert before_duplicate == (len(submitted), len(received), len(source_reads), len(sock.actions))
        evidence["duplicate_reply"] = "no resubmit, model call, source fetch, or QQ export"
        next_text, _ = await run_case("later-text-only", event(text("separate turn without images"), message_id=base_id + 4))
        assert any(msg["role"] == "user" and prior_text_marker in json.dumps(msg["content"])
                   for msg in next_text["messages"])
        assert any(msg["role"] == "assistant" and RESPONSE in json.dumps(msg["content"])
                   for msg in next_text["messages"])
        assert not list(_images(next_text))
        evidence["cases"]["later-text-only"]["history_contains_prior_user_and_delivered_reply"] = True
        await run_case("history-jpeg-without-quote", event(text(RECALL_JPEG), message_id=base_id + 40), recall=True)
        history_case = evidence["cases"]["history-jpeg-without-quote"]
        assert not history_case["cdn_reads"] and not history_case["onebot_actions"] and not history_case["root_attachments"]
        token, _ = await run_case("only-platform-token", event(text("no fetchable source"), seg("image", file="just-token.image"),
                                                               message_id=base_id + 5))
        external, _ = await run_case("unverified-public-url", event(text("arbitrary source"), seg("image", file="spoof.png",
                                       url=THIRD_PARTY, file_size=len(png)), message_id=base_id + 6))
        bad, _ = await run_case("content-is-not-an-image", event(text("not really an image"), seg("image", file="spoof.jpg",
                                url=f"{CDN}/dec09-invalid", file_size=len(invalid)), message_id=base_id + 7))
        multi_original, _ = await run_case("current-two-local-originals", multi_event)
        multi_quote, _ = await run_case("quote-two-local-originals", event(reply(str(base_id + 13)), text("the first then second"),
                                                                           message_id=base_id + 14))
        app.model_role_settings.update({"roles": {"vision": {"enabled": True, "channel_id": "dec09-qq-vision",
                                                               "model_id": "fixture"}}})
        vision_main, specialist = await run_case("quote-two-vision-role", event(reply(str(base_id + 13)), text("vision now on"),
                                                                                message_id=base_id + 15), vision_count=2)
        app.model_role_settings.update({"roles": {"vision": None}})
        nested, _ = await run_case("quote-nested-forward", event(reply(str(base_id + 20)), text("not auto-forwarded"),
                                                                message_id=base_id + 16))
        foreign, _ = await run_case("quote-cross-conversation", event(reply(str(base_id + 21)), text("not my conversation"),
                                                                     message_id=base_id + 17))
        file_wire, _ = await run_case("current-plain-document", event(
            seg("file", file_name="current.tsv", file_id="tsv-id", file_size=len(document)), text("this document"),
            message_id=base_id + 30))
        assert document.decode() in _texts(file_wire) and b64encode(document).decode() not in json.dumps(file_wire)
        assert document.decode() not in roots_by_case["current-plain-document"].model_dump_json()
        evidence["cases"]["current-plain-document"]["decoded_text_at_model_no_original"] = True
        _configure_qq(app, {"reply": {"private_always_reply": False}})
        await run_case("no-reply-policy", event(text("no active reply"), seg("image", file="no-reply.image",
                       url=f"{CDN}/dec09-passive", file_size=len(png)), message_id=base_id + 10), calls_model=False)
        _configure_qq(app, {"reply": {"private_always_reply": True},
                            "content_safety": {"enabled": True, "keyword_patterns": ["discardfixture"]}})
        await run_case("content-policy-denied", event(text("discardfixture"), seg("image", file="blocked.image",
                       url=f"{CDN}/dec09-blocked", file_size=len(png)), message_id=base_id + 11), calls_model=False)
        _configure_qq(app, {"whitelist": {"enabled": True, "allowed_ids": [str(PEER)]}})
        await run_case("sender-denied", event(text("not allowed"), seg("image", file="denied.image",
                       url=f"{CDN}/dec09-denied", file_size=len(png)), user_id=PEER + 1, message_id=base_id + 8), calls_model=False)

        # Test the stored projection against a different trigger, even when it still has the old root and locator.
        latest = roots_by_case["later-text-only"]
        route = LLMRoute(channel_id="chat", model_id="chat")
        for name in ("current-cdn-png", "quote-previous-jpeg"):
            original = roots_by_case[name]
            projection = CurrentContentAdapter().to_user_message(original)
            image, = (part for part in projection.content if part.type == "image")
            context, _ = frozen_test_routes(tmp_path, original)
            context.trigger_event = latest
            assert admitted_media_part(image, run=context, run_id=context.run_state.run_id, route=route,
                                       operation=Operation.CHAT) == (None, "current_attachment_authority_unavailable")
        evidence["new_trigger_with_stale_root_and_locator"] = "both new receipts rejected"

        # A delivered question consumes a typed answer, not a new execution.
        # Its own CDN receipt is usable only for this bot and this Run.
        incoming = roots_by_case["current-cdn-png"]
        context, _ = frozen_test_routes(tmp_path, latest)
        supplement = incoming.model_copy(update={
            "event_type": EventType.INTERACTION_RESPONSE, "execution": None,
            "payload": InteractionResponsePayload(run_id=context.run_state.run_id, interaction_id=new_wait_id(),
                interaction_kind=InteractionKind.INPUT, content=incoming.payload.content),
        })
        context.trigger_event = supplement
        [image] = [p for p in CurrentContentAdapter().to_user_message(supplement).content if p.type == "image"]
        admitted, reason = admitted_media_part(image, run=context, run_id=context.run_state.run_id, route=route,
                                               operation=Operation.CHAT)
        assert not reason and admitted.media.sources[0].value == b64encode(png).decode()
        context.trigger_event = supplement.model_copy(update={"raw_payload": {**supplement.raw_payload, "self_id": "9"}})
        assert admitted_media_part(image, run=context, run_id=context.run_state.run_id, route=route,
                                   operation=Operation.CHAT) == (None, "current_attachment_authority_unavailable")

        if output := os.environ.get("YICHEN_ARTIFACT_EVIDENCE"):
            path = Path(output) / "qq-image-wire-20261209.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(evidence, ensure_ascii=True, indent=2) + "\n", encoding="utf-8")

        cases = evidence["cases"]
        originals = [("image/jpeg", jpeg), ("image/png", png)]
        assert list(_images(from_action)) == list(_images(quoted)) == originals[:1]
        assert not cases["quote-previous-jpeg"]["quoted_attachment_reference"]
        assert list(_images(multi_original)) == list(_images(multi_quote)) == originals
        assert [image for body in specialist for image in _images(body)] == originals and CAPTION in _texts(vision_main)
        assert not any(list(_images(wire)) for wire in (next_text, token, external, bad, nested, foreign, vision_main))
        assert [jpeg_path.read_bytes(), png_path.read_bytes()] == [jpeg, png]
        # An expired connection-identity proof can be refreshed independently of media.
        assert set(cases["only-platform-token"]["onebot_actions"]) <= {"get_login_info"}
        assert all(not cases[name]["cdn_reads"] for name in ("sender-denied", "content-policy-denied", "no-reply-policy"))
        assert cases["quote-cross-conversation"]["reply_readiness"][0]["reason"] == "conversation_mismatch"
        for name in ("quote-cross-conversation", "quote-nested-forward"):
            assert set(cases[name]["onebot_actions"]) <= {"get_login_info", "get_msg"} and not cases[name]["root_attachments"]
        assert list(_images(cdn)) == [("image/png", png)], cases["current-cdn-png"]
        assert cases["content-is-not-an-image"]["attachment_errors"] == [
            {"event": "onebot.image.materialization_failed", "reason": "invalid_image"}]
        assert source_reads == ["/dec09-current", "/dec09-invalid"]
    finally:
        sidecar.stop()


def _configure_qq(app, values):
    app.napcat_settings.update(values)
    app.napcat_connector.update_settings(app.napcat_settings.load())
