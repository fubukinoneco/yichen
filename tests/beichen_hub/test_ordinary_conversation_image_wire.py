"""Ordinary native chat through the production sidecar and OpenAI HTTP adapter."""

from __future__ import annotations

from base64 import b64decode, b64encode
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
from threading import Event, Thread, local
from time import monotonic, sleep

from PIL import Image, PngImagePlugin

from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from core.beichen_hub.connectors.onebot_server import OneBotReverseWebSocketServer
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from tests.beichen_hub.test_native_media_qa023 import attachment_payload
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder,
    _start_with_trusted_activity_host,
    conversation_request,
    resource_fixture,
)


MAIN = "dec09-main"
VISION = "dec09-vision"
OWNER = "person-01"
WORKSPACE = "workspace-01"
HISTORY = DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
CAPTION = "Synthetic specialist caption"
ANSWER = "Synthetic main acknowledgement (no inference)"
TEXT_BODY = "synthetic-source-body-for-current-chat"
HISTORY_REQUEST = "Read the first picture I sent in this chat (synthetic test)."
VISION_HISTORY_REQUEST = "Use today's image setting to read that first picture again."


def test_ordinary_conversation_sends_only_admitted_image_originals(tmp_path, monkeypatch):
    wires = []
    reject_roles = set()
    requested_original = []
    requested_caption = []

    class Loopback(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            role = self.path.split("/")[1]
            status = 400 if role in reject_roles else 200
            if status == 400:
                result = {"error": {"message": "fixture does not accept image input", "code": "fixture_image_rejected"}}
            elif role == "main" and HISTORY_REQUEST in _texts(body) and len(requested_original) < 2:
                requested_original.append(True)
                result = _request_history_image(body, "image/png")
            elif role == "main" and VISION_HISTORY_REQUEST in _texts(body) and len(requested_caption) < 2:
                requested_caption.append(True)
                result = _request_history_image(body, "image/png")
            else:
                result = {"choices": [{"message": {"content": CAPTION if role == "vision" else ANSWER},
                                       "finish_reason": "stop"}],
                          "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}
            wires.append((self.path, status, body))
            raw = json.dumps(result).encode("ascii")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    with ThreadingHTTPServer(("127.0.0.1", 0), Loopback) as provider:
        endpoint = provider.server_address
        original_connect = socket.socket.connect
        original_socketpair = socket.socketpair
        pair_state = local()

        # On Windows asyncio's private self-pipe uses a TCP loopback socket pair.
        def socketpair(*args, **kwargs):
            pair_state.active = True
            try:
                return original_socketpair(*args, **kwargs)
            finally:
                pair_state.active = False

        def connect(sock, target):
            is_self_pipe = getattr(pair_state, "active", False) and target[0] in {"127.0.0.1", "::1"}
            assert target == endpoint or is_self_pipe, "fixture blocks all non-provider socket connects"
            return original_connect(sock, target)

        with monkeypatch.context() as isolated:
            isolated.setenv("NO_PROXY", "127.0.0.1,localhost")
            isolated.setenv("no_proxy", "127.0.0.1,localhost")
            isolated.setenv("YICHEN_LLM_OPENAI_DEC09_LOOPBACK_KEY", "ordinary-chat-loopback-fixture-only")
            isolated.setattr(OneBotReverseWebSocketServer, "start", lambda *args, **kwargs: None)
            isolated.setattr(socket.socket, "connect", connect)
            isolated.setattr(socket, "socketpair", socketpair)
            thread = Thread(target=provider.serve_forever, daemon=True)
            thread.start()
            try:
                _verify_ordinary_conversation(tmp_path, endpoint[1], wires, reject_roles)
            finally:
                provider.shutdown()
                thread.join(5)
                assert not thread.is_alive()


def _verify_ordinary_conversation(tmp_path, port, wires, reject_roles):
    resources = resource_fixture(tmp_path / "resources")
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resources))
    channels_path = resources / "core/llm_core/config/channels.json"
    config = json.loads(channels_path.read_text(encoding="utf-8"))
    config["channels"] = [
        {"channel_id": channel, "provider_id": "openai", "adapter": "openai", "enabled": True,
         "base_url": f"http://127.0.0.1:{port}/{slug}/v1", "auth_kind": "bearer",
         "credential_ref": "env:YICHEN_LLM_OPENAI_DEC09_LOOPBACK_KEY", "max_concurrent": 1,
         "channel_role": kind, "models": [{"model_id": "fixture", "provider_model": model,
                                            "operations": [operation], "capabilities": caps}]}
        for channel, slug, kind, model, operation, caps in (
            (MAIN, "main", "chat", "fixture-main-no-vision-flag", "chat", ["tool_calling"]),
            (VISION, "vision", "vision", "fixture-specialist", "image_understanding", ["vision_input"]),
        )
    ]
    channels_path.write_text(json.dumps(config), encoding="utf-8")
    primary = {"enabled": True, "channel_id": MAIN, "model_id": "fixture"}
    specialist = {"enabled": True, "channel_id": VISION, "model_id": "fixture"}
    role_path = roots.data_root / "runtime_state/beichen_hub/native_frontend.json"
    role_path.parent.mkdir(parents=True)
    role_path.write_text(json.dumps({"schema_version": "1.0", "roles": {
        "primary_chat": primary, "vision": {**specialist, "enabled": False},
    }}), encoding="utf-8")

    uploads = roots.data_root / "uploads"
    uploads.mkdir()
    png, jpg = uploads / "still.png", uploads / "with-orientation.jpg"
    with Image.new("RGB", (9, 5), (19, 129, 209)) as image:
        image.save(png)
        exif = Image.Exif()
        exif[274] = 6
        image.save(jpg, exif=exif)
        image.save(uploads / "sticker.gif")
        image.save(uploads / "image.webp", lossless=True)
        metadata = PngImagePlugin.PngInfo()
        metadata.add_text("synthetic_padding", "x" * 5 * 1024 * 1024)
        image.save(uploads / "oversize.png", pnginfo=metadata)
    txt, doc, damaged = [uploads / name for name in ("excerpt.txt", "document.pdf", "damaged.png")]
    txt.write_text(TEXT_BODY, encoding="utf-8")
    doc.write_bytes(b"%PDF-1.7\nsynthetic-pdf-binary-body\n%%EOF")
    damaged.write_bytes(b"fixture not an image")
    image_rows = [(png, "image", "image/png"), (jpg, "image", "image/jpeg")]
    original = [(mime, path.read_bytes()) for path, _, mime in image_rows]
    evidence = {"origin": "ordinary beichen.conversation.submit; native transfer descriptors are fixture input",
                "provider": "real OpenAI adapter to isolated loopback; no inference; fixture role only",
                "main_vision_input_declared": False,
                "source_images": [_image_summary(mime, data) for mime, data in original], "cases": {}}

    sidecar = SidecarApplicationRuntime(roots)
    try:
        sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
        sidecar.bind_native_owner_person(OWNER)
        _start_with_trusted_activity_host(sidecar)
        sidecar.grant_bootstrap_effects("1" * 64)
        app = sidecar.application
        assert app is not None
        roles = app.model_role_settings
        assert roles.get(for_chat_images=True)["roles"]["vision"]["enabled"] is False
        evidence["limits"] = {"max_model_inline_bytes": app.llm_core_runtime.artifacts.settings.max_inline_bytes,
                              "oversize_fixture_bytes": (uploads / "oversize.png").stat().st_size}

        def dispatch(operation, request_id, payload, trace):
            response = CaptureResponder()
            sidecar.handle(SidecarRequest(request_id, operation, trace, payload, 65536), response, Event())
            return response

        sessions = {}
        def conversation(case, items, *, text=None, expected_error=None, admit=True, existing_session=None):
            before = len(wires)
            origin = conversation_request(f"dec09-{case}")
            session_id = existing_session
            if session_id is None:
                session_id = sidecar.conversation_history.mutate_native_session(
                    source_workspace_id=WORKSPACE, actor_id=OWNER, operation="create",
                    request={"mutation_id": sha256(case.encode()).hexdigest()[:32],
                             "target": {"kind": "beichen"}, "title": case})["session"]["session"]["conversation_id"]
            sessions[case] = session_id
            payload = {**origin.payload, "text": f"ordinary synthetic {case}" if text is None else text,
                       "session_id": session_id, "history_workspace_id": HISTORY,
                       "attachments": [attachment_payload(path, i, kind, mime)
                                       for i, (path, kind, mime) in enumerate(items, 1)],
                       "beichen_trusted_host_scope": {
                           "owner_id": OWNER, "principal_id": "native-principal-01",
                           "workspace_id": WORKSPACE, "desktop_session_id": session_id,
                           "desktop_worker_generation": 1, "host_command_operator": True,
                       }}
            start = dispatch("conversation.submit", origin.request_id, payload, origin.trace)
            events = list(start.events)
            if not admit:
                assert start.result is None and start.failure and start.failure[0] == expected_error, start.failure
                assert len(wires) == before
                evidence["cases"][case] = {"request_id": origin.request_id, "admission": "rejected",
                                            "error": start.failure[0], "wire": []}
                return []
            assert start.failure is None and start.result is not None, (case, start.failure, start.result)
            run_id = start.result["run_id"]
            deadline = monotonic() + 12
            while monotonic() < deadline:
                read = dispatch("conversation.poll", f"read-{case}", {"request_id": origin.request_id}, origin.trace)
                events.extend(read.events)
                if read.failure is not None or read.result is not None and read.result["status"] != "pending":
                    break
                sleep(0.075)
            else:
                raise AssertionError(f"no terminal receipt for case {case}")
            if expected_error:
                assert read.failure is not None and read.failure[0] == expected_error, (case, read.failure, read.result)
            else:
                assert read.failure is None and read.result["status"] == "completed" and read.result["run_id"] == run_id, (
                    case, read.failure, read.result)
                assert ANSWER in json.dumps(events)
            history = sidecar.conversation_history.list_messages(workspace_id=HISTORY, actor_id=OWNER,
                                                               session_id=session_id)["messages"]
            assert any(m["role"] == "user" for m in history)
            model_trace = dispatch("beichen.conversation.trace", f"trace-{case}", {
                "request_id": origin.request_id, "schema_version": 1, "flow": "message", "category": "model",
                "current_owner_person_id": OWNER, "current_workspace_id": WORKSPACE, "current_worker_generation": 1,
            }, origin.trace)
            assert model_trace.failure is None and model_trace.result["lookup_status"] == "found"
            selected = wires[before:]
            observed = [{"route": path, "status": status, "model": body["model"],
                         "images": [_image_summary(mime, data) for mime, data in _images(body)],
                         "contains_caption": CAPTION in _texts(body),
                         "references": _references(_texts(body))}
                        for path, status, body in selected]
            evidence["cases"][case] = {
                "request_id": origin.request_id, "run_id": run_id, "admission": "accepted",
                "terminal": "failed" if read.failure else "completed", "error": read.failure[0] if read.failure else None,
                "visible_history_roles": [m["role"] for m in history], "wire": observed,
                "model_trace": model_trace.result["page"],
            }
            return selected

        marker = "native-scope-inkstone-4831"
        [main] = conversation("direct", [*image_rows, (txt, "file", "text/plain"), (doc, "file", "application/pdf")], text=marker)
        _assert_wire(main, "main", original)
        assert TEXT_BODY in _texts(main[2]) and "local_utf8_text" in _texts(main[2])
        assert "BEICHEN_FILE_ATTACHMENT" in _texts(main[2]) and "document.pdf" in _texts(main[2])
        assert b64encode(doc.read_bytes()).decode("ascii") not in json.dumps(main[2])
        assert "synthetic-pdf-binary-body" not in _texts(main[2]) and CAPTION not in _texts(main[2])
        evidence["cases"]["direct"]["file_controls"] = {"txt_content_extracted": True, "pdf_original_sent": False}

        [followup] = conversation("same-session-followup", [], text="Continue our discussion.",
                                  existing_session=sessions["direct"])
        _assert_wire(followup, "main", [])
        followup_messages = json.dumps(followup[2]["messages"], ensure_ascii=False)
        assert sum(msg["role"] == "user" and marker in json.dumps(msg["content"])
                   for msg in followup[2]["messages"]) == 1
        assert sum(msg["role"] == "assistant" and ANSWER in json.dumps(msg["content"])
                   for msg in followup[2]["messages"]) == 1
        assert evidence["cases"]["direct"]["run_id"] != evidence["cases"]["same-session-followup"]["run_id"]
        assert str(uploads) not in followup_messages and TEXT_BODY not in followup_messages
        evidence["cases"]["same-session-followup"]["prior_roles_verified"] = ["user", "assistant"]
        discovery, history_call, history_response = conversation("same-session-read-original", [], text=HISTORY_REQUEST,
                                                     existing_session=sessions["direct"])
        _assert_wire(discovery, "main", [])
        _assert_wire(history_call, "main", [])
        _assert_wire(history_response, "main", original[:1])

        plain = "Explicitly without attachment: file:///uploads/still.png and https://invalid.test/still.png"
        [text_only] = conversation("plain-image-references", [], text=plain)
        _assert_wire(text_only, "main", [])
        other_messages = json.dumps(text_only[2]["messages"], ensure_ascii=False)
        assert marker not in other_messages and ANSWER not in other_messages
        assert plain in _texts(text_only[2])

        roles.update({"roles": {"vision": None}})
        [only] = conversation("image-only-no-vision-binding", [image_rows[1]], text="")
        _assert_wire(only, "main", original[1:])

        [references] = conversation("reference-only", [
            (uploads / "image.webp", "image", "image/webp"), (uploads / "sticker.gif", "image", "image/gif"),
            (uploads / "oversize.png", "image", "image/png"), (damaged, "image", "image/png"),
        ])
        _assert_wire(references, "main", [])
        assert _texts(references[2]).count("image_format_not_admitted") == 2
        assert "model_inline_limit" in _texts(references[2]) and "invalid_image_original" in _texts(references[2])

        reject_roles.add("main")
        [rejection] = conversation("main-rejects", [image_rows[0]], expected_error="beichen.agent_model_failed")
        _assert_wire(rejection, "main", original[:1], status=400)
        reject_roles.clear()

        roles.update({"roles": {"vision": specialist}})
        discover, select, via_vision, caption = conversation("history-after-vision-enabled", [],
            text=VISION_HISTORY_REQUEST, existing_session=sessions["direct"])
        for request in (discover, select, caption):
            _assert_wire(request, "main", [])
        _assert_wire(via_vision, "vision", original[:1])
        assert CAPTION in json.dumps(caption[2]["messages"])
        first, second, main = conversation("vision-on", image_rows)
        _assert_wire(first, "vision", original[:1])
        _assert_wire(second, "vision", original[1:])
        _assert_wire(main, "main", [])
        assert _texts(main[2]).count(f"<image_caption>{CAPTION}</image_caption>") == 2

        reject_roles.add("vision")
        rejected_vision, main = conversation("vision-rejects", [image_rows[0]])
        _assert_wire(rejected_vision, "vision", original[:1], status=400)
        _assert_wire(main, "main", [])
        assert CAPTION not in _texts(main[2]) and "<image_caption>" in _texts(main[2])
        reject_roles.clear()

        # Simulate a persisted selection whose IMAGE_UNDERSTANDING route disappeared.
        saved = json.loads(role_path.read_text(encoding="utf-8"))
        saved["roles"]["vision"] = {**specialist, "model_id": "no-longer-in-catalog"}
        role_path.write_text(json.dumps(saved), encoding="utf-8")
        state = roles.get(for_chat_images=True)["roles"]["vision"]
        assert state["enabled"] is True
        public_roles = roles.get()
        evidence["unresolvable_vision_public_role"] = public_roles["roles"]["vision"]
        evidence["unresolvable_vision_binding_problem"] = public_roles.get("vision_binding_problem")
        [closed] = conversation("unavailable-vision", [image_rows[0]])
        _assert_wire(closed, "main", [])
        assert "vision_role_route_unavailable" in _texts(closed[2])

        other = tmp_path / "not-owned.png"
        other.write_bytes(original[0][1])
        conversation("outside-attachment-root", [(other, "image", "image/png")], admit=False,
                     expected_error="beichen.attachment_unavailable")
        assert [(mime, path.read_bytes()) for path, _, mime in image_rows] == original
    finally:
        sidecar.stop()

    output = os.environ.get("YICHEN_ARTIFACT_EVIDENCE")
    if output:
        path = Path(output) / "ordinary-beichen-image-wire-20261209.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(evidence, ensure_ascii=True, indent=2) + "\n", encoding="utf-8")


def _assert_wire(wire, role, expected_images, *, status=200):
    path, received, body = wire
    assert path == f"/{role}/v1/chat/completions" and received == status
    assert body["model"] == {"main": "fixture-main-no-vision-flag", "vision": "fixture-specialist"}[role]
    assert list(_images(body)) == expected_images


def _images(body):
    for message in body["messages"]:
        if not isinstance(message.get("content"), list):
            continue
        for part in message["content"]:
            if part["type"] == "image_url":
                label, _, value = part["image_url"]["url"].partition(",")
                assert label.startswith("data:") and label.endswith(";base64")
                yield label.removeprefix("data:").removesuffix(";base64"), b64decode(value, validate=True)


def _request_history_image(body, mime):
    rows = [json.JSONDecoder().raw_decode(line.split("Historical attachment: ", 1)[1])[0]
            for line in _texts(body).splitlines() if "Historical attachment: " in line]
    target = next(row for row in rows if row.get("mime_type") == mime)
    tools = {entry["function"]["name"] for entry in body["tools"]}
    if "history_read_attachment" in tools:
        tool = "history_read_attachment"
        args = {key: target[key] for key in ("source_id", "attachment_id")}
    else:
        tool = "beichen_describe_capability"
        assert tool in tools
        args = {"name": target["read_capability_id"], "target_kind": "tool"}
    return {"choices": [{"message": {"content": "", "tool_calls": [{"id": tool,
        "type": "function", "function": {"name": tool, "arguments": json.dumps(args)}}]}, "finish_reason": "tool_calls"}]}


def _texts(body):
    return "\n".join(part.get("text", "") if isinstance(part, dict) else part
                     for message in body["messages"] if message["role"] == "user"
                     for part in (message["content"] if isinstance(message["content"], list) else [message["content"]]))


def _references(message):
    return [json.JSONDecoder().raw_decode(value.lstrip())[0] for value in message.split("[BEICHEN_MEDIA_REFERENCE]")[1:]]


def _image_summary(mime, data):
    return {"mime": mime, "bytes": len(data), "sha256": sha256(data).hexdigest()}
