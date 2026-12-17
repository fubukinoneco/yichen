"""Isolated native Beichen route; only loopback HTTP, no real provider or install."""

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from core.beichen_hub.conversation_citations import _marked_sources, _tool_replies, native_text_sha256
from core.beichen_hub.conversation_history import ConversationHistoryStore, DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
from core.beichen_hub.public_web import (
    PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_CONVERSATION_SUBJECT, PUBLIC_WEB_POLICY_OPERATION, PUBLIC_WEB_TOOL,
    canonical_public_web_url, public_web_approval_prompt, public_web_receipt, public_web_source_ref,
)
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.llm_core import ChatMessage, ContentPart, ToolCall

from .test_deepseek_default_channel import USER_FLASH_MODEL
from .test_native_text_stream import CHART, _native_payload
from .test_sidecar_application import (
    CaptureResponder, _TrustedActivityHostGateway, _pin_test_primary_chat, conversation_request, resource_fixture,
)
from .test_tool_approval_directory_access import review_arguments


RAW_URL = "HTTPS://EXAMPLE.COM:443/Case"
URL = "https://example.com/Case"
BODY = "Exact public page; fixture only."
REF = public_web_source_ref(URL)
OTHER_REF = public_web_source_ref("https://example.com/Other")
RECEIPT = {"url": URL, "source_identity_ref": REF, "body_excerpt": BODY, "content_sha256": native_text_sha256(BODY)}
MARKER = f"[[cite:{REF}]]"
NO_PROOF_MARKER = f"[[cite:{OTHER_REF}]]"
OWNER = {"actor_id": "person-01", "source_workspace_id": "workspace-01"}
HISTORY = {"actor_id": OWNER["actor_id"], "workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID}


def _create(store, mutation_id):
    return store.mutate_native_session(**OWNER, operation="create", request={
        "mutation_id": mutation_id * 32, "target": {"kind": "beichen"}, "title": "Reading",
    })["session"]["session"]


@pytest.mark.parametrize("url", [
    "http://example.com/Case", "https://example.com:80/Case", "https://user@example.com/Case",
    "https://example.com/Case?", "https://example.com/Case#", "https://example.com/%2e%2e/Case",
    "https://accounts.example.com/Case", "https://example.com/%6cogin", "https://example.com/token=secret",
    "https://localhost/Case", "https://127.0.0.1/Case", "https://example.com/Bad%XX",
])
def test_public_web_preflight_rejects_unsafe_or_nonexact_targets(url):
    assert canonical_public_web_url(url) is None


def test_citation_candidates_need_plain_markers_and_retained_exact_tool_pairs():
    assert canonical_public_web_url(RAW_URL) == URL
    assert public_web_source_ref(URL) != public_web_source_ref(URL.lower())
    assert public_web_receipt(RECEIPT | {"body_excerpt": BODY + "!"}, canonical_url=URL) is None
    assert _marked_sources(f"\\{MARKER}\n\n`{MARKER}`\n\n```\n{MARKER}\n```\n\n[{MARKER}](https://example.com/)") == ()
    assert _marked_sources(f"First. {MARKER}\n\nSecond. {NO_PROOF_MARKER} {MARKER}") == (REF, OTHER_REF)

    call = ChatMessage(role="assistant", tool_calls=[ToolCall(call_id="read-a", name=PUBLIC_WEB_TOOL, arguments={"url": RAW_URL})])
    result = ChatMessage(role="tool", tool_call_id="read-a", content=[ContentPart(type="text", text=json.dumps({
        "status": "succeeded", "output": RECEIPT,
    }))])
    assert _tool_replies([call, result], (REF,)) == {"read-a": ({"url": RAW_URL}, RECEIPT)}
    assert _tool_replies([result], (REF,)) == {}  # Tool receipt alone survived compaction.
    assert _tool_replies([call], (REF,)) == {}
    assert _tool_replies([call, result, call, result], (REF,)) == {}
    assert _tool_replies([call, result], (OTHER_REF,)) == {}


def test_private_citations_require_exact_current_final_block_and_disappear_on_close(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    session, other = _create(store, "a"), _create(store, "b")
    request_id = "conversation-0000000000000001"
    target = {"session_id": session["conversation_id"], "request_id": request_id}
    final = f"Confirmed. {MARKER}"
    blocks = [{"kind": "text", "text": "Working draft"}, {"kind": "text", "text": f" \t\r\n\n{final}"}]
    store.record_message(**HISTORY, **target, message_id=f"{request_id}:assistant", role="assistant",
                         text=f"Working draft\n\n{final}", attachments=[], blocks=blocks)
    row = [{"source_ref": REF, "url": URL}]
    read = OWNER | target | {"text_sha256": native_text_sha256(final)}
    store.record_native_public_citations(**OWNER, **target, delivered_text="Working draft", citations=row)
    assert store.native_public_citations(**read) == []
    store.record_native_public_citations(**OWNER, **target, delivered_text=final, citations=row)
    reopened = ConversationHistoryStore(tmp_path)
    assert reopened.native_public_citations(**read) == row
    for mismatch in ({"text_sha256": native_text_sha256("Working draft")}, {"request_id": "different"},
                     {"session_id": other["conversation_id"]}, {"actor_id": "visitor"},
                     {"source_workspace_id": "wrong"}):
        assert reopened.native_public_citations(**(read | mismatch)) == []
    public_history = reopened.list_messages(**HISTORY, session_id=target["session_id"])
    assert URL not in str(public_history) and BODY not in str(public_history)
    reopened.mutate_native_session(**OWNER, operation="close", request={
        "mutation_id": "c" * 32, "session": session, "expected_revision": 1,
    })
    assert reopened.native_public_citations(**read) == []
    with reopened._connect() as connection:
        assert connection.execute("SELECT COUNT(*) FROM conversation_native_public_citations").fetchone()[0] == 0


def test_native_root_approval_streams_chart_and_table_before_private_citation_commit(tmp_path, monkeypatch, request):
    unverified = " ".join(f"[[cite:web-source:{i:064x}]]" for i in range(16))
    fragments = (
        "Confirmed. " + MARKER[:1], MARKER[1:] + "\n\nAgain. " + MARKER[:30], MARKER[30:] + "\n\nCode: `",
        MARKER, "`", f".\n\nUnverified: {unverified} {NO_PROOF_MARKER}\n\nTarget.\n\n",
        CHART[:-4], CHART[-4:], "\n| Item | Total |\n| --- | ---: |\n",
    )
    rows = [f"| {index} | {index + 1} |\n" for index in range(1, 33)]
    live_intro = ("Confirmed. \u2026\n\nAgain. \u2026\n\nCode: \u2026.\n\nUnverified: "
                  + " ".join(["\u2026"] * 17) + "\n\nTarget.\n\n" + "".join(fragments[-3:]))
    first_preview = live_intro + "".join(rows[:4])
    full_preview = live_intro + "".join(rows)
    final = "".join(fragments + tuple(rows)) + "\nDone."
    allow_rows, allow_terminal = threading.Event(), threading.Event()
    root_id, resume_id = "conversation-0000000000000011", "conversation-0000000000000012"
    trace = conversation_request(root_id).trace
    provider_receipts, sent, live_samples = [], [], []

    class Host(_TrustedActivityHostGateway):
        def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
            if operation == PUBLIC_WEB_POLICY_OPERATION:
                assert payload == {"url": URL}
                assert parent_request_id in {root_id, resume_id}
                return {"site_policy_generation": 0}
            if operation == PUBLIC_WEB_CAPABILITY:
                sent.append((parent_request_id, payload, timeout_seconds))
                return dict(RECEIPT)
            return super().request(parent_request_id=parent_request_id, operation=operation,
                                   payload=payload, timeout_seconds=timeout_seconds)

    def wire(method, path, json_body):
        assert (method, path, json_body["model"]) == ("POST", "/chat/completions", "deepseek-v4-flash")
        assert json_body["stream"] is True
        messages = json_body["messages"]
        names = {tool["function"]["name"]: tool["function"]["parameters"] for tool in json_body["tools"]}
        paired = {call["id"]: call["function"]["name"] for item in messages if item["role"] == "assistant"
                  for call in item.get("tool_calls", [])}
        delivered = [(paired.get(item["tool_call_id"]), json.loads(item["content"]))
                     for item in messages if item["role"] == "tool"]
        index = len(provider_receipts)
        provider_receipts.append(delivered)
        if index == 5:
            assert (PUBLIC_WEB_TOOL, {"status": "succeeded", "output": RECEIPT}) in delivered
            message, finish = {"reasoning_content": "private final reasoning"}, "stop"
        else:
            assert not sent
            if index == 0:
                assert PUBLIC_WEB_TOOL not in names
                name, args = "beichen_describe_capability", {"name": PUBLIC_WEB_CAPABILITY}
            elif index == 2:
                name, args = "beichen_describe_capability", {"name": "beichen.tool_approval.review"}
            elif index == 3:
                blocked, = [result for name, result in delivered if name == PUBLIC_WEB_TOOL]
                name, args = "review_tool_approval", review_arguments(blocked["output"]["review_reference"])
            else:
                assert names[PUBLIC_WEB_TOOL]["required"] == ["url"]
                assert names[PUBLIC_WEB_TOOL]["additionalProperties"] is False
                name, args = PUBLIC_WEB_TOOL, {"url": RAW_URL}
            assert name in names
            message, finish = {
                "reasoning_content": f"synthetic-reasoning-{index}", "tool_calls": [{
                    "id": f"read-fixture-call-{index}", "type": "function",
                    "function": {"name": name, "arguments": json.dumps(args)},
                }],
            }, "tool_calls"
        return f"synthetic-reply-{index}", message, finish

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            response_id, message, finish = wire(self.command, self.path, body)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(delta, reason=None):
                event = {"id": response_id, "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
                self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode("utf-8"))
                self.wfile.flush()

            emit({"role": "assistant", "reasoning_content": message["reasoning_content"]})
            if finish == "tool_calls":
                emit({"tool_calls": [call | {"index": index} for index, call in enumerate(message["tool_calls"])]})
            else:
                for piece in (*fragments, *rows[:4]):
                    emit({"content": piece})
                if not allow_rows.wait(15):
                    return
                for row in rows[4:]:
                    emit({"content": row})
                if not allow_terminal.wait(15):
                    return
                emit({"content": "\nDone."})
            emit({}, finish)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()

    endpoint = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    request.addfinalizer(endpoint.server_close)
    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    monkeypatch.setenv("no_proxy", "127.0.0.1,localhost")
    monkeypatch.setenv("YICHEN_LLM_DEEPSEEK_PUBLIC_WEB_FIXTURE", "loopback-fixture-only")
    resources = resource_fixture(tmp_path / "resources")
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resources))
    _pin_test_primary_chat(roots)
    catalog_path = resources / "core/llm_core/config/channels.json"
    catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    channel = next(row for row in catalog["channels"] if row["channel_id"] == "deepseek")
    channel.update(enabled=True, credential_ref="env:YICHEN_LLM_DEEPSEEK_PUBLIC_WEB_FIXTURE",
                   base_url=f"http://127.0.0.1:{endpoint.server_port}",
                   models=[{**USER_FLASH_MODEL, "default_parameters": {"thinking": {"type": "enabled"}}}])
    catalog_path.write_text(json.dumps(catalog), encoding="utf-8")
    roles_path = roots.data_root / "runtime_state/beichen_hub/native_frontend.json"
    roles = json.loads(roles_path.read_text(encoding="utf-8"))
    roles["roles"]["primary_chat"].update(channel_id="deepseek", model_id="deepseek_flash")
    roles_path.write_text(json.dumps(roles), encoding="utf-8")

    sidecar = SidecarApplicationRuntime(roots)
    server = threading.Thread(target=endpoint.serve_forever, daemon=True)
    server.start()
    request.addfinalizer(lambda: server.join(5))
    request.addfinalizer(endpoint.shutdown)
    try:
        sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
        sidecar.bind_native_owner_person(OWNER["actor_id"])
        sidecar.start(host_gateway=Host())
        sidecar.grant_bootstrap_effects("1" * 64)

        def call(operation, request_id, payload):
            reply = CaptureResponder()
            sidecar.handle(SidecarRequest(request_id, operation, trace, payload, 96 * 1024), reply, threading.Event())
            return reply

        native = sidecar.conversation_history
        session = _create(native, "a")["conversation_id"]
        other_session = _create(native, "b")["conversation_id"]
        citation_request = {"session_id": session, "request_id": resume_id, "text_sha256": native_text_sha256(final)}

        def citations(**query):
            return call("conversation.session_citations", "fixture-citation-lookup",
                        {**OWNER, "worker_generation": 1, "request": citation_request | query})

        def submit(request_id, **interaction):
            payload = _native_payload(request_id)
            payload.update(session_id=session, **interaction)
            payload["beichen_trusted_host_scope"]["desktop_session_id"] = session
            reply = call("conversation.submit", request_id, payload)
            assert reply.failure is None and reply.result, reply.failure
            events = list(reply.events)
            for seq in range(600):
                polled = call("conversation.poll", f"fixture-poll-{seq}", {"request_id": request_id})
                events.extend(polled.events)
                assert polled.failure is None, (polled.failure, events, provider_receipts)
                if polled.result["status"] != "pending":
                    return polled.result, events
                if request_id == resume_id:
                    frames = [item for kind, item in events if kind == "delta" and item["kind"] == "visible_text_delta"]
                    preview = "".join(frame["text"] for frame in frames)
                    if (preview == first_preview and not allow_rows.is_set()
                            or preview == full_preview and not allow_terminal.is_set()):
                        assert {(frame["request_id"], frame["run_id"]) for frame in frames} == {(resume_id, waiting["run_id"])}
                        assert len({frame["attempt_id"] for frame in frames}) == 1
                        assert not [item for kind, item in events if kind == "delta" and item["kind"] == "text"]
                        assert citations().result == {"citations": []}
                        live_samples.append(preview)
                        (allow_rows if preview == first_preview else allow_terminal).set()
                time.sleep(0.02)
            pytest.fail(f"No native terminal: {events!r}")

        waiting, events = submit(root_id)
        assert waiting["status"] == "waiting_for_interaction", (waiting, events, provider_receipts)
        prompt, = [payload for kind, payload in events if kind == "status" and payload.get("kind") == "confirmation_request"]
        assert prompt["subject"] == PUBLIC_WEB_CONVERSATION_SUBJECT
        assert prompt["prompt"] == public_web_approval_prompt(URL, conversation=True) and RAW_URL not in str(prompt)
        assert sent == []
        done, events = submit(resume_id, text="", interaction_response={
            "run_id": prompt["run_id"], "interaction_id": prompt["interaction_id"], "kind": "confirmation", "decision": "accepted",
        })
        assert done["status"] == "completed", (done, events, provider_receipts)
        assert done["run_id"] == waiting["run_id"] and live_samples == [first_preview, full_preview]
        assert ("delta", {"kind": "text", "text": final}) in events
        assert sent == [(resume_id, {"url": URL, "expected_site_policy_generation": 0}, 15.0)]
        assert len(provider_receipts) == 6

        expected = {"citations": [{"source_ref": REF, "url": URL}]}
        read = citations()
        assert read.failure is None and read.result == expected
        assert citations(request_id=root_id).result == {"citations": []}
        assert citations(session_id=other_session).result == {"citations": []}
        assert citations(text_sha256=native_text_sha256(final + "!")).result == {"citations": []}
        public = native.list_messages(**HISTORY, session_id=session)
        assert BODY not in str(public) and public["messages"][-1]["text"] == final
        reopened = ConversationHistoryStore(roots.data_root)
        assert reopened.native_public_citations(**OWNER, **citation_request) == expected["citations"]
    finally:
        allow_rows.set()
        allow_terminal.set()
        sidecar.stop()
