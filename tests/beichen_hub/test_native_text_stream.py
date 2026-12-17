"""Verify native preview before a loopback provider releases its terminal."""

from __future__ import annotations

import json
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from core.beichen_hub.native_text_stream import NativeTextStreams, _PREVIEW_BYTES, _PublicBody
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    SidecarApplicationRuntime,
    _validate_conversation_payload,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.llm_core import EventType, LLMEvent, LLMRoute, Operation, TimingInfo
from core.openai_wire import ChatStream, ResponsesStream
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder,
    _pin_test_primary_chat,
    _TrustedActivityHostGateway,
    conversation_request,
    resource_fixture,
)


CHART = '```yc1\n{"type":"bar","title":"Totals","values":{"A":2,"B":3}}\n```\n'
CITATION = "[[cite:web-source:" + "a" * 64 + "]]"


def _native_payload(request_id: str) -> dict:
    payload = dict(conversation_request(request_id).payload)
    payload.update(
        history_workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        native_visible_text_stream=True,
        beichen_trusted_host_scope={
            "owner_id": payload["actor_id"], "principal_id": "a" * 64,
            "workspace_id": payload["workspace_id"], "desktop_session_id": payload["session_id"],
            "desktop_worker_generation": 1, "host_command_operator": True,
        },
    )
    return payload


@pytest.mark.parametrize("changed", ["owner", "operator", "history", "agent_bridge", "non_native"])
def test_native_preview_opt_in_is_not_a_generic_conversation_parameter(tmp_path, changed):
    payload = _native_payload("request-a")
    owner = "person-01"
    if changed == "owner":
        owner = "different-owner"
    elif changed == "operator":
        del payload["beichen_trusted_host_scope"]["host_command_operator"]
    elif changed == "history":
        payload["history_workspace_id"] = "non-native-history"
    elif changed == "agent_bridge":
        payload["activity_context"]["projection"]["surface"]["surface_id"] = "desktop:agent-bridge"
    else:
        owner = None
    with pytest.raises(ValueError, match="beichen.conversation_visible_text_scope_invalid"):
        _validate_conversation_payload(payload, allowed_root=tmp_path, native_stream_owner=owner)


def test_public_body_holds_split_controls_and_releases_whole_chart_then_prose():
    body = _PublicBody()
    assert body.feed("Before\n`") == "Before\n"
    assert body.feed(CHART[1:-2]) == ""
    assert body.feed(CHART[-2:] + "After.\n") == CHART + "After.\n"
    assert body.feed('{"channel":"ai_avatar",') == ""
    assert body.feed('"action":"secret"}\nIgnored') == ""
    for unsafe in ["<think>secret", "```json\nsecret", "  /meme command", "[hidden"]:
        assert not _PublicBody().feed(unsafe).strip()
    rejected = CHART.replace('"title":"Totals"', '"action":"control"')
    assert _PublicBody().feed("Trusted prefix.\n" + rejected + "Deferred") == "Trusted prefix.\n"


def test_public_body_holds_split_citations_without_blocking_closed_chart_or_merging_lines():
    original = f"Left{CITATION}right.\r\n\r\n{CITATION}\r\n\r\n`{CITATION}` is code.\n\n{CHART}After."
    expected = f"Left\u2026right.\r\n\r\n\u2026\r\n\r\n\u2026 is code.\n\n{CHART}After."
    for split in range(len(original) + 1):
        body = _PublicBody()
        assert body.feed(original[:split]) + body.feed(original[split:]) == expected
    body = _PublicBody()
    assert "".join(body.feed(char) for char in original) == expected

    body = _PublicBody()
    assert body.feed(f"Text {CITATION[:-1]}") == "Text "
    assert body.feed(f"] `{CITATION}`") == "\u2026 "
    assert body.feed(" closes the single code span.") == "\u2026 closes the single code span."


@pytest.mark.parametrize("unknown, released", [
    ("[[cite:other:" + "a" * 64 + "]]", ""),
    (CITATION.replace("a" * 64, "A" * 64), ""),
    (CITATION[:-1], ""),
    (CITATION[:-2] + "a" * 256, ""),
    (f"[{CITATION}](https://example.com/)", ""),
    (f"`{CITATION}", ""),
    (f"`{CITATION}``", ""),
    (f"``{CITATION}``", ""),
    (f"\\{CITATION}", "\\"),
    ("`{\"action\":\"private\"}`", ""),
    ("<think>private</think>", ""),
])
def test_public_body_resumes_only_past_the_known_markers(unknown, released):
    original = f"Proof deferred. {CITATION}\n\nBefore {unknown}\n\n{CHART}Not released."
    expected = f"Proof deferred. \u2026\n\nBefore {released}"
    assert _PublicBody().feed(original) == expected
    body = _PublicBody()
    assert "".join(body.feed(char) for char in original) == expected


def test_public_citation_placeholder_cannot_create_a_fence_or_expose_a_slash_command():
    assert _PublicBody().feed(CITATION + CHART) == "\u2026"
    assert _PublicBody().feed(CITATION + " /meme fixture\n" + CHART) == "\u2026"


def _llm_event(kind, sequence, attempt, data=None, *, run="run-a"):
    return LLMEvent(
        event_type=kind, task_id="task-a", request_id="model-request-a", trace_id=run,
        route=LLMRoute(channel_id="loopback", model_id="fixture"), operation=Operation.CHAT,
        sequence=sequence, attempt=attempt, timing=TimingInfo(submitted_at=datetime.now(timezone.utc)),
        data=data or {},
    )


@pytest.mark.parametrize("retire", ["cancel", "revoke"])
def test_retry_cancel_and_revocation_never_replay_or_deliver_into_another_request(retire):
    streams = NativeTextStreams()
    authorized = True
    stream = streams.open("request-a", "run-a", lambda: True)
    assert stream is not None and streams.find("run-a", "request-b") is None
    assert streams.find("run-b", "request-a") is None
    assert streams.open("request-a", "run-a", lambda: True) is None
    assert stream.begin("inv-one", lambda: authorized)

    stream.receive("inv-one", _llm_event(EventType.STREAM_STARTED, 1, 1))
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 2, 1, {"native_text": "first"}))
    assert stream.drain("different-invocation") == []
    first, = stream.drain("inv-one")
    assert first == {"kind": "visible_text_delta", "run_id": "run-a", "request_id": "request-a",
                     "attempt_id": "inv-one:1", "text": "first"}
    assert stream.drain("inv-one") == []

    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 3, 1, {"native_text": "discard on retry" + CITATION[:30]}))
    stream.receive("inv-one", _llm_event(EventType.STREAM_RESET, 4, 1))
    stream.receive("inv-one", _llm_event(EventType.STREAM_STARTED, 5, 2))
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 100, 2, {"native_text": "wrong run"}, run="run-b"))
    stream.receive("inv-old", _llm_event(EventType.STREAM_DELTA, 100, 2, {"native_text": "wrong invocation"}))
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 6, 2, {"native_text": "second"}))
    reset, second = stream.drain("inv-one")
    assert reset == {key: value for key, value in first.items() if key != "text"} | {"kind": "visible_text_reset"}
    assert (second["attempt_id"], second["text"]) == ("inv-one:2", "second")

    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 7, 2, {"native_text": CITATION[:30]}))
    if retire == "cancel":
        stream.invalidate()
        reset, = stream.drain(None)
    else:
        authorized = False  # While the provider is idle, clear the displayed attempt too.
        reset, = stream.drain("inv-one")
    assert (reset["kind"], reset["attempt_id"]) == ("visible_text_reset", "inv-one:2")
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 8, 2, {"native_text": CITATION[30:] + "revoked"}))
    assert stream.drain("inv-one") == []
    streams.close(stream)
    assert streams.find("run-a", "request-a") is None
    assert not stream.begin("inv-two", lambda: True)


def test_citation_placeholder_counts_against_the_preview_byte_budget():
    stream = NativeTextStreams().open("request-a", "run-a", lambda: True)
    assert stream is not None and stream.begin("inv-one", lambda: True)
    stream.receive("inv-one", _llm_event(EventType.STREAM_STARTED, 1, 1))
    near_limit = "a" * (_PREVIEW_BYTES - 2)
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 2, 1, {"native_text": near_limit}))
    assert [frame["text"] for frame in stream.drain("inv-one")] == [near_limit]
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 3, 1, {"native_text": CITATION}))
    stream.receive("inv-one", _llm_event(EventType.STREAM_DELTA, 4, 1, {"native_text": "!"}))
    assert stream.drain("inv-one") == []


def test_preview_clean_completion_is_reconciled_but_a_tool_turn_is_reset():
    stream = NativeTextStreams().open("request-a", "run-a", lambda: True)
    assert stream is not None
    for invocation, terminal in (("inv-one", {"text": "same body", "finish_reason": "stop"}),
                                 ("inv-two", {"text": "looking", "tool_calls": [{"id": "tool-a"}]})):
        assert stream.begin(invocation, lambda: True)
        stream.receive(invocation, _llm_event(EventType.STREAM_STARTED, 1, 1))
        stream.receive(invocation, _llm_event(EventType.STREAM_DELTA, 2, 1, {"native_text": "looking"}))
        frames = stream.drain(invocation)
        assert frames[-1]["kind"] == "visible_text_delta"
        stream.receive(invocation, _llm_event(EventType.TASK_COMPLETED, 3, 1, terminal))
        frames = stream.drain(None)
        assert [frame["kind"] for frame in frames] == ([] if invocation == "inv-one" else ["visible_text_reset"])


def _sse(stream, event):
    stream.feed("data: " + json.dumps(event))
    stream.feed("")


def test_typed_wire_previews_only_assistant_body_but_still_assembles_split_tool_calls():
    public = []
    chat = ChatStream(emit_public_text=lambda index, text: public.append((index, text)))
    def chunk(delta, finish=None):
        return {"id": "fixture", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}

    _sse(chat, chunk({"role": "assistant", "reasoning_content": "private thought"}))
    _sse(chat, chunk({"content": "public"}))
    _sse(chat, chunk({"content": "tool-side note", "tool_calls": [{
        "index": 0, "id": "call_one", "function": {"name": "inspect", "arguments": '{"a":'},
    }]}))
    _sse(chat, chunk({"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]}, "tool_calls"))
    chat.feed("data: [DONE]")
    chat.feed("")
    assert public == [(0, "public")]
    message = chat.finish()["choices"][0]["message"]
    assert message["reasoning_content"] == "private thought"
    assert message["tool_calls"] == [{"id": "call_one", "type": "function",
                                       "function": {"name": "inspect", "arguments": '{"a":1}'}}]

    public.clear()
    responses = ResponsesStream(emit_public_text=lambda index, text: public.append((index, text)))
    for index, phase in enumerate(("commentary", "unknown", "final_answer")):
        _sse(responses, {"type": "response.output_item.added", "output_index": index,
                         "item": {"type": "message", "role": "assistant", "id": phase, "phase": phase}})
        for part in (0, 1):
            _sse(responses, {"type": "response.output_text.delta", "output_index": index, "item_id": phase,
                             "content_index": part, "delta": f"{phase}:{part}"})
    assert public == [(2, "final_answer:0")]


@pytest.mark.parametrize("mode", ["native", "tool_turn", "no_opt_in", "unsupported_route"])
def test_native_submit_and_exact_poll_respect_the_live_provider_boundary(tmp_path, monkeypatch, mode):
    allow_chart = threading.Event()
    allow_terminal = threading.Event()
    received = []

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            received.append((self.path, body))
            self.send_response(200)
            if body.get("stream") is not True:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({"id": "local-fixture", "choices": [{"index": 0,
                    "message": {"role": "assistant", "content": "Only committed."}, "finish_reason": "stop"}]}).encode())
                return
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(delta, finish=None):
                event = {"id": "local-fixture", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
                self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode("utf-8"))
                self.wfile.flush()

            def finish(reason):
                emit({}, reason)
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()

            emit({"role": "assistant", "reasoning_content": "private wire reasoning"})
            if mode == "tool_turn":
                if len(received) == 1:
                    emit({"content": "Looking."})
                    if allow_chart.wait(10):
                        emit({"tool_calls": [{"index": 0, "id": "read_only_listing", "type": "function", "function": {
                            "name": "beichen_list_capabilities", "arguments": '{"query":',
                        }}]})
                        emit({"tool_calls": [{"index": 0, "function": {"arguments": '"notes"}'}}]})
                        finish("tool_calls")
                elif len(received) == 2:
                    emit({"content": "Matched."})
                    if allow_terminal.wait(10):
                        finish("stop")
                return
            emit({"content": "Before.\n"})
            emit({"content": CHART[:-4]})
            if allow_chart.wait(10):
                emit({"content": CHART[-4:] + "\nAfter"})
            if allow_terminal.wait(10):
                emit({"content": " live."})
                finish("stop")

    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as endpoint:
        monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
        monkeypatch.setenv("no_proxy", "127.0.0.1,localhost")
        monkeypatch.setenv("YICHEN_LLM_OPENAI_NATIVE_PREVIEW_FIXTURE_KEY", "loopback-fixture-only")
        resources = resource_fixture(tmp_path / "resources")
        roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resources))
        _pin_test_primary_chat(roots)
        channels_path = resources / "core/llm_core/config/channels.json"
        config = json.loads(channels_path.read_text(encoding="utf-8"))
        config["channels"] = [{
            "channel_id": "local_test", "provider_id": "openai", "adapter": "openai", "enabled": True,
            "base_url": f"http://127.0.0.1:{endpoint.server_port}/v1", "auth_kind": "bearer", "max_concurrent": 1,
            "credential_ref": "env:YICHEN_LLM_OPENAI_NATIVE_PREVIEW_FIXTURE_KEY", "channel_role": "chat",
            "models": [{"model_id": "local_all", "provider_model": "synthetic-stream", "operations": ["chat"],
                        "capabilities": ["tool_calling"] if mode == "unsupported_route" else ["streaming", "tool_calling"]}],
        }]
        channels_path.write_text(json.dumps(config), encoding="utf-8")
        server = threading.Thread(target=endpoint.serve_forever, daemon=True)
        server.start()
        sidecar = SidecarApplicationRuntime(roots)
        try:
            sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
            sidecar.bind_native_owner_person("person-01")
            sidecar.start(host_gateway=_TrustedActivityHostGateway())
            sidecar.grant_bootstrap_effects("1" * 64)

            request_id = "native-delayed-stream"
            trace = conversation_request(request_id).trace
            submitted = CaptureResponder()
            payload = _native_payload(request_id)
            if mode == "no_opt_in":
                del payload["native_visible_text_stream"]
            sidecar.handle(SidecarRequest(request_id, "conversation.submit", trace, payload, 96 * 1024),
                           submitted, threading.Event())
            assert submitted.failure is None and submitted.result is not None
            run_id = submitted.result["run_id"]
            all_events = list(submitted.events)
            assert not [payload for _, payload in all_events if payload["kind"] == "visible_text_delta"]

            poll_count = 0

            def poll(target=request_id):
                nonlocal poll_count
                poll_count += 1
                responder = CaptureResponder()
                sidecar.handle(SidecarRequest(f"fixture-poll-{poll_count}", "conversation.poll", trace,
                                              {"request_id": target}, 96 * 1024), responder, threading.Event())
                if target == request_id:
                    all_events.extend(responder.events)
                return responder

            def frames(kind):
                return [payload for event, payload in all_events if event == "delta" and payload["kind"] == kind]

            def preview():
                return "".join(frame["text"] for frame in frames("visible_text_delta"))

            def poll_until(predicate):
                deadline = time.monotonic() + 7
                while time.monotonic() < deadline:
                    result = poll()
                    assert result.failure is None
                    if predicate(result):
                        return result
                    if result.result is not None and result.result.get("status") == "completed":
                        pytest.fail(f"unexpected early terminal; events: {all_events}")
                    time.sleep(0.02)
                pytest.fail(f"timed out while polling; sent={len(received)}, result={result.result}, events={all_events}")

            if mode == "native":
                poll_until(lambda _: preview() == "Before.\n")
                wrong = poll("another-conversation")
                assert wrong.failure == ("beichen.conversation_not_found", False) and not wrong.events
                assert not frames("text")
                allow_chart.set()
                poll_until(lambda _: preview() == "Before.\n" + CHART + "\nAfter")
                assert not frames("text") and not frames("visible_text_reset")
                provisionals = frames("visible_text_delta")
                assert {(row["request_id"], row["run_id"]) for row in provisionals} == {(request_id, run_id)}
                assert len({row["attempt_id"] for row in provisionals}) == 1
                allow_terminal.set()
                expected = "Before.\n" + CHART + "\nAfter live."
            elif mode == "tool_turn":
                poll_until(lambda _: preview() == "Looking.")
                allow_chart.set()
                poll_until(lambda _: preview() == "Looking.Matched.")
                first, second = frames("visible_text_delta")
                reset, = frames("visible_text_reset")
                assert first["attempt_id"] == reset["attempt_id"] != second["attempt_id"]
                visible_sequence = [payload for event, payload in all_events
                                    if event == "delta" and payload["kind"].startswith("visible_text_")]
                assert visible_sequence == [first, reset, second]
                assert "".join(frame["text"] for frame in frames("text")) == "Looking."
                allow_terminal.set()
                expected = "Looking.\n\nMatched."
            else:
                expected = "Only committed."

            result = poll_until(lambda reply: reply.result is not None and reply.result.get("status") == "completed")
            assert result.result["run_id"] == run_id
            assert "".join(frame["text"] for frame in frames("text")) == expected
            assert len(received) == (2 if mode == "tool_turn" else 1)
            assert all(path == "/v1/chat/completions" for path, _ in received)
            assert all(body.get("stream", False) is (mode in {"native", "tool_turn"}) and body["tools"]
                       for _, body in received)
            if mode == "tool_turn":
                tool, = [message for message in received[1][1]["messages"] if message["role"] == "tool"]
                result = json.loads(tool["content"])
                assert tool["tool_call_id"] == "read_only_listing" and result["status"] == "succeeded"
                assert isinstance(result["output"]["cards"], list)
            elif mode != "native":
                assert not frames("visible_text_delta") and not frames("visible_text_reset")
            assert sidecar.conversation_history is not None
            history = sidecar.conversation_history.list_messages(
                workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id="person-01", session_id="session-01",
            )["messages"]
            assert [message["role"] for message in history] == ["user", "assistant"]
            assert history[-1]["text"] == expected and "visible_text_delta" not in json.dumps(history)
            assert poll().failure == ("beichen.conversation_not_found", False)
        finally:
            allow_chart.set()
            allow_terminal.set()
            sidecar.stop()
            endpoint.shutdown()
            server.join(5)
