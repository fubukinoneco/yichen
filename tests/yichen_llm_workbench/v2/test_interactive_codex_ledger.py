from __future__ import annotations

import json
import hashlib
from threading import Event, Thread
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from time import monotonic
from uuid import uuid4

import pytest
import httpx

from core.yichen_llm_workbench.v2.agent_runtime.ledger import item_id, usage_fact, valid_ledger_event
from core.yichen_llm_workbench.v2.agent_runtime.provider_items import ChatStream, InteractiveWireOptions, InvalidStream, ResponsesStream
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, timing_facts, valid_timing_segment, valid_timing_update
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager

from ..channel_fixture import apply_fixture_channel, publish_fixture_channels
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


def _segments(events):
    return [segment for event in events for segment in timing_facts(event["kind"], event["payload"])]


def test_timeline_does_not_make_pre_dispatch_and_unknown_into_elapsed_time():
    from time import monotonic_ns

    turn_id, epoch, effect, attempt = (uuid4().hex for _ in range(4))
    timing = PhysicalTiming.tool(effect, attempt, turn_id, epoch)
    assert valid_timing_segment(timing.marker) and timing.marker["start_offset_ms"] is None
    skipped = timing.settle("not_executed")
    assert valid_timing_segment(skipped) and skipped["duration_ms"] is None
    assert valid_timing_update(timing.marker, skipped) and not valid_timing_update(skipped, timing.marker)
    started = monotonic_ns()
    timing.observe(started, started + 4_000_000)
    unknown = timing.settle("unknown")
    resolved = timing.settle("succeeded")
    assert unknown["duration_ms"] == resolved["duration_ms"] == 4
    assert valid_timing_update(unknown, resolved)
    assert not valid_timing_update(unknown, unknown)
    assert not valid_timing_update(unknown, {**resolved, "clock_epoch": uuid4().hex})
    assert not valid_timing_segment({**resolved, "duration_ms": False})


def test_physical_tool_observation_does_not_run_before_the_fence_or_control_outcome(monkeypatch):
    from types import SimpleNamespace
    from tests.yichen_llm_workbench.current_runtime.test_task_runtime_tools import setup, _common_descriptor

    descriptor = _common_descriptor()
    observations, calls = [], []

    def call_backend(*_args, **_kwargs):
        calls.append("physical")
        raise OSError("unknown remote effect")

    def record(start, end):
        observations.append((start, end))
        raise RuntimeError("observer unavailable")

    def deny(_request):
        raise OSError("fence unavailable")

    backend = SimpleNamespace(descriptor_ref=descriptor.descriptor_ref, execute=call_backend)
    runtime, _, _, arguments, _ = setup(monkeypatch, descriptor, backend)
    with pytest.raises(OSError, match="fence unavailable"):
        runtime.execute(**arguments, before_dispatch=deny, observe_execution=record)
    assert observations == calls == []
    result = runtime.execute(**arguments, observe_execution=record)
    assert calls == ["physical"] and result.outcome.outcome_known is False
    [(start, end)] = observations
    assert start is not None and end >= start


def test_usage_does_not_treat_boolean_absence_or_subfields_as_billable_total():
    fact = usage_fact("a" * 32, kind="model", usage={"input_tokens": False, "total_tokens": 7,
        "output_tokens": 7, "provider_usage": {"completion_tokens_details": {"reasoning_tokens": 4}}},
        unknown=False, timings={"elapsed_ms": 11})
    assert fact["status"] == "reported"
    assert fact["input_tokens"] is None and fact["total_tokens"] is None
    assert fact["output_tokens"] == 7 and fact["reasoning_output_tokens"] == 4
    assert fact["first_token_ms"] is None and fact["decode_ms"] is None
    missing = usage_fact("b" * 32, kind="compaction", usage=None, unknown=False, timings=None)
    assert missing["status"] == "unreported" and missing["output_tokens"] is None
    unknown = usage_fact("c" * 32, kind="model", usage=None, unknown=True, timings=None)
    assert unknown["status"] == "unknown" and unknown["total_tokens"] is None


@pytest.mark.parametrize(("elapsed", "first", "expected"), [
    (10, 0, 0), (10, 10, 10), (10, 11, None), (10, True, None),
    (10, -1, None), (10, 1.5, None), (None, 5, None), (2**53, 5, None),
])
def test_usage_preserves_only_measured_first_event_within_same_request(elapsed, first, expected):
    fact = usage_fact(uuid4().hex, kind="model", usage=None, unknown=False,
        timings={"elapsed_ms": elapsed, "first_token_ms": first, "decode_ms": 8})
    assert fact["first_token_ms"] == expected
    assert fact["decode_ms"] == (8 if elapsed == 10 else None)
    assert fact["status"] == "unreported"
    event = {"turn_id": uuid4().hex, "turn_epoch": uuid4().hex, **fact}
    assert valid_ledger_event("model.usage", event)
    assert valid_ledger_event("model.usage", {**event, "first_token_ms": None})


def test_stream_requires_complete_terminal_and_exact_item_identity():
    def frame(stream, data):
        stream.feed("data: " + json.dumps(data))
        stream.feed("")

    stream = ResponsesStream()
    frame(stream, {"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "message", "id": "answer"}})
    with pytest.raises(InvalidStream, match="exact"):
        frame(stream, {"type": "response.output_text.delta", "output_index": 0,
                       "item_id": "another", "delta": "not this item"})
    with pytest.raises(InvalidStream, match="terminal"):
        stream.finish()
    with pytest.raises(InvalidStream, match="unterminated"):
        list(ResponsesStream.iter_lines([b"data: unfinished"]))


def test_chat_stream_assembles_tool_and_deepseek_terminal_usage_without_reasoning_disclosure():
    live = []
    stream = ChatStream(emit=live.append)

    def frame(delta, *, reason=None, usage=None):
        stream.feed("data: " + json.dumps({"id": "response-1", "choices": [{"index": 0, "delta": delta,
            "finish_reason": reason}], "usage": usage}))
        stream.feed("")

    frame({"reasoning_content": "opaque private thought"})
    frame({"content": "Progress.", "tool_calls": [{"index": 0, "id": "call_exact",
        "function": {"name": "tool_name", "arguments": '{"k":'}}]})
    frame({"tool_calls": [{"index": 0, "function": {"arguments": 'true}'}}]})
    frame({}, reason="tool_calls", usage={"prompt_tokens": 6, "completion_tokens": 3, "total_tokens": 9})
    with pytest.raises(InvalidStream, match="terminal"):
        stream.finish()
    stream.feed("data: [DONE]")
    stream.feed("")
    result = stream.finish()
    assert result["usage"]["total_tokens"] == 9
    [call] = result["choices"][0]["message"]["tool_calls"]
    assert call["id"] == "call_exact" and json.loads(call["function"]["arguments"]) == {"k": True}
    assert live == [{0: {"item_type": "assistant_message", "text": "Progress."}}]


@pytest.mark.parametrize("same_id", [True, False])
def test_terminal_chat_stream_cannot_offer_one_of_two_calls(same_id):
    from types import SimpleNamespace

    from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError

    validated = []
    descriptor = SimpleNamespace(descriptor_ref="tool:read", description="Read", input_schema={"type": "object"},
                                 validate_arguments=validated.append)
    codec = InteractiveCodec((descriptor,), native=True, responses=False, structured=False)
    [name] = codec.tools
    stream = ChatStream()
    first = {"index": 0, "id": "call_first", "function": {"name": name, "arguments": "{}"}}
    second = {**first, "index": 1, "id": "call_first" if same_id else "call_second"}
    frame = {"id": "fixture", "choices": [{"delta": {"tool_calls": [first, second]}, "finish_reason": "tool_calls"}]}
    stream.feed("data: " + json.dumps(frame))
    stream.feed("")
    with pytest.raises(InvalidStream, match="terminal"):
        stream.finish()
    stream.feed("data: [DONE]")
    stream.feed("")
    [choice] = stream.finish()["choices"]
    with pytest.raises(InteractiveError, match=r"response_invalid\.multiple_calls"):
        codec.decode({"text": "", "tool_calls": choice["message"]["tool_calls"], "finish_reason": choice["finish_reason"]})
    assert not validated


@pytest.mark.parametrize("invalid", [{"role": "user"}, {"status": "incomplete"}, {"status": "in_progress"}])
def test_responses_interactive_message_cannot_be_final_when_identity_or_status_is_invalid(invalid):
    from core.openai_wire import responses_items
    from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError

    data = {"output": [{"type": "message", "role": "assistant", "phase": "final_answer", "status": "completed",
                        "content": [{"type": "output_text", "text": "bogus final"}], **invalid}]}
    assert "invalid_assistant" not in responses_items(data)[0]
    codec = InteractiveCodec((), native=True, responses=True, structured=False)
    with pytest.raises(InteractiveError, match=r"response_invalid\.assistant_item"):
        codec.decode({"text": "bogus final", "status": "completed",
                      "interactive_items": responses_items(data, mark_invalid_assistant=True)})


@pytest.mark.parametrize(("native", "responses"), [(True, False), (True, True), (False, False)],
                         ids=["chat", "responses", "json_compat"])
def test_only_advertised_tool_argument_rejections_are_correctable(native, responses):
    from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, _ToolArgumentsRejected
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError
    from core.yichen_llm_workbench.v2.tools.data_chart import create_data_chart_descriptor

    descriptor = create_data_chart_descriptor(checked_at_unix_ms=0)
    codec = InteractiveCodec((descriptor,), native=native, responses=responses, structured=not native)
    [known] = codec.tools

    def response(arguments, *, name=known):
        function = {"name": name, "arguments": arguments}
        if responses:
            return {"text": "", "tool_calls": [{"type": "function_call", "call_id": "call_local", **function}]}
        if native:
            return {"text": "", "tool_calls": [{"type": "function", "id": "call_local", "function": function}]}
        return {"text": json.dumps({"tool": function})}

    for arguments, reason in (({"action": "read_guide", "chart_type": 2}, "tool_arguments_schema"),
                              ([1], "tool_arguments_json"), ('{"broken":', "tool_arguments_json")):
        with pytest.raises(_ToolArgumentsRejected, match="response_invalid") as caught:
            codec.decode(response(arguments))
        assert caught.value.name == known
        assert caught.value.call_id == ("call_local" if native else None)
        assert caught.value.reason == reason
    assert codec.decode({**response({}), "status": "incomplete"}).incomplete

    over_limit = [{"value": "x" * (64 * 1024)}]
    if native:
        over_limit.append(json.dumps(over_limit[0]))
    for arguments in over_limit:
        with pytest.raises(_ToolArgumentsRejected, match="response_invalid") as caught:
            codec.decode(response(arguments))
        assert caught.value.name == known
        assert caught.value.reason == "tool_arguments_too_large"

    rejected = [response({}, name="not_advertised")]
    if not native:
        rejected.append({"text": '{"tool":{"name":null}}'})
    for data in rejected:
        with pytest.raises(InteractiveError, match="response_invalid") as caught:
            codec.decode(data)
        assert not isinstance(caught.value, _ToolArgumentsRejected)


@pytest.mark.parametrize("native", [False, True])
def test_identical_authorized_tool_sets_keep_the_same_prompt_prefix(native):
    from types import SimpleNamespace

    from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec

    first, second = [
        SimpleNamespace(descriptor_ref="tool:" + name, description="Operate " + name,
                        input_schema={"type": "object"})
        for name in ("alpha", "beta")
    ]
    def prefix(descriptors):
        return InteractiveCodec(descriptors, native=native, responses=False, structured=False).start()
    assert prefix((first, second)) == prefix((second, first))
    assert prefix((first, second)) != prefix((first,))


def test_private_ollama_stream_projects_provider_reported_decode_not_network_time():
    from core.yichen_llm_workbench.contracts import ChannelConfig, JobRequest, ModelSpec, Operation, RuntimeConfig
    from core.yichen_llm_workbench.providers import ProviderClient

    class Content(httpx.SyncByteStream):
        def __iter__(self):
            import time
            yield b'{"message":{"thinking":"private"},"done":false}\n'
            time.sleep(0.015)
            yield b'{"message":{"content":"visible"},"done":false}\n'
            yield b'{"done":true,"done_reason":"stop","prompt_eval_count":4,"eval_count":2,"eval_duration":10000000}\n'

    def handler(request):
        body = json.loads(request.content)
        assert request.url.path == "/api/chat" and body["options"]["num_predict"] == 512
        return httpx.Response(200, stream=Content())

    model = ModelSpec(model_id="model", provider_model="test-model", operations={Operation.CHAT})
    channel = ChannelConfig(channel_id="ollama", provider_id="ollama", adapter="ollama", enabled=True,
        base_url="http://127.0.0.1:11434/api", auth_kind="none", models=[model], options={"api_variant": "native"})
    observed = []

    def observe(kind, payload):
        observed.append((kind, payload))

    observe.interactive = InteractiveWireOptions(512, True, False)
    client = ProviderClient(channel, RuntimeConfig(), transport=httpx.MockTransport(handler))
    client.bind_wire_observer(observe)
    try:
        result = client.execute(JobRequest.model_construct(job_id="interactive-test", step_id="attempt-test",
            channel_id=channel.channel_id, model_id=model.model_id, operation=Operation.CHAT,
            input={"messages": [{"role": "user", "content": "test"}]}, parameters={}), model)
    finally:
        client.close()
    timings = next(payload["timings"] for kind, payload in observed if kind == "model_response")
    assert timings["decode_ms"] == 10 and timings["first_token_ms"] is not None
    assert result["data"]["interactive_items"] == [{"index": 0, "item_type": "assistant_message", "text": "visible"},
                                                     {"index": 1, "item_type": "reasoning"}]
    assert result["usage"]["total_tokens"] == 6 and "private" not in json.dumps(observed)


def test_reopen_queue_recovers_record_only_and_keeps_receipt_actor_bound(tmp_path):
    from core.conversation_framework.owner import ConversationFramework
    from core.conversation_framework.contracts import FrameworkActor

    actor = FrameworkActor(subject_id="local-test", workspace_id="fixture", core_admin=True)
    root = tmp_path / "conversations"
    owner = ConversationFramework(root, resolve_actor=lambda: actor, model_options=lambda: ())
    try:
        scope = _scope(owner.dispatch, "Cold queue fixture")
        binding = owner.issue_binding(**scope)
        request_id, turn_id, turn_epoch = uuid4().hex, uuid4().hex, uuid4().hex
        text = "queued content" * 30
        entry = {"entry_id": uuid4().hex, "turn_id": turn_id, "turn_epoch": turn_epoch, "text": text,
            "attachment_ids": [], "model_option_ref": None, "_owner": {"subject_id": actor.subject_id,
                "owner_epoch": binding.owner_epoch, "revision": binding.authority_revision}}
        receipt = {"request_id": request_id, "request_sha256": "a" * 64, "action": "queue", "revision": 1,
                   "entry_id": entry["entry_id"], "turn_id": turn_id, "turn_epoch": turn_epoch, "disposition": "queued"}
        old = binding.read_queue()
        assert old == {"revision": 0, "paused": False, "entries": []}
        binding.append_event(uuid4().hex, "queue.state", queue_event(old, [entry], paused=False,
            record=entry, receipt=receipt, receipt_subject=actor.subject_id))
        assert binding.read_queue()["entries"][0]["text"] == text
    finally:
        owner.close()

    with_owner = ConversationFramework(root, resolve_actor=lambda: actor, model_options=lambda: ())
    try:
        page = with_owner.read_events(**scope)
        assert page["queue"] == {"revision": 2, "paused": False, "entries": []}
        queued, cleared = [event["payload"] for event in page["events"] if event["kind"] == "queue.state"]
        assert queued["revision"] == 1 and queued["entries"][0]["text"] == text[:256]
        assert cleared["revision"] == 2 and cleared["entries"] == [] and not cleared["paused"]
        assert "_receipt" not in json.dumps(page) and "_owner" not in json.dumps(page)
        assert not any(event["kind"] == "turn.state" for event in page["events"])
        opened, closed = _segments(page["events"])
        assert opened["kind"] == closed["kind"] == "queue" and opened["state"] == "open"
        assert closed["state"] == "unknown" and closed["duration_ms"] is None
        assert closed["segment_id"] == opened["segment_id"] and closed["start_offset_ms"] == opened["start_offset_ms"]
        assert with_owner.read_events(**scope)["events"] == page["events"]  # A second read never synthesizes facts.
        rebound = with_owner.issue_binding(**scope)
        assert rebound.read_queue() == page["queue"]
        assert rebound.lookup_queue_receipt(request_id) == receipt
        actor = FrameworkActor(subject_id="different-admin", workspace_id="fixture", core_admin=True)
        assert with_owner.issue_binding(**scope).lookup_queue_receipt(request_id) is None
    finally:
        with_owner.close()


@pytest.mark.parametrize("ending", ["completed", "truncated", "phase_conflict", "commentary_only", "partial_only"])
def test_real_responses_sse_live_then_typed_durable_usage(tmp_path, monkeypatch, ending):
    from core.yichen_llm_workbench.v2.agent_runtime import provider_items, runtime as turn_runtime

    monkeypatch.setattr(provider_items, "responses_protocol", lambda channel: channel.options.get("api_variant") == "responses")
    monkeypatch.setattr(turn_runtime, "responses_protocol", provider_items.responses_protocol)
    release = Event()
    send_terminal = Event()
    model_wires = []
    commentary = {"id": "provider-progress", "type": "message", "role": "assistant", "phase": "commentary",
                  "content": [{"type": "output_text", "text": "Reading the example."}]}
    final = {"id": "provider-final", "type": "message", "role": "assistant",
             "phase": "partial_answer" if ending == "partial_only" else "final_answer",
             "content": [{"type": "output_text", "text": "The result."}]}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/responses"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            model_wires.append(wire)
            assert wire["stream"] is True
            assert wire["store"] is False and "reasoning.encrypted_content" in wire["include"]
            if len(model_wires) == 2:
                assert [item.get("phase") for item in wire["input"] if item.get("role") == "assistant"] == ["commentary", "final_answer"]
                [reasoning] = [item for item in wire["input"] if item.get("type") == "reasoning"]
                assert reasoning["encrypted_content"] == "secret" and reasoning["summary"] == []
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def send(kind, **payload):
                self.wfile.write(("data: " + json.dumps({"type": kind, **payload}) + "\n\n").encode())
                self.wfile.flush()

            send("response.output_item.added", output_index=0, item={**commentary, "content": []})
            send("response.output_text.delta", output_index=0, item_id=commentary["id"], delta="Reading ")
            assert release.wait(10)
            send("response.output_text.delta", output_index=0, item_id=commentary["id"], delta="the example.")
            send("response.output_item.done", output_index=0, item=commentary)
            if ending != "commentary_only":
                send("response.output_item.added", output_index=2, item={**final, "content": []})
                send("response.output_text.delta", output_index=2, item_id=final["id"], delta="The result.")
                send("response.output_item.done", output_index=2, item=final)
            assert send_terminal.wait(10)
            if ending == "truncated":
                return
            settled = {**commentary, "phase": "final_answer"} if ending == "phase_conflict" else commentary
            if ending == "commentary_only":
                send("response.completed", response={"status": "completed", "id": "provider-private", "output": [settled]})
                return
            send("response.completed", response={"status": "completed", "id": "provider-private",
                "output": [settled, {"type": "reasoning", "id": "provider-reasoning", "encrypted_content": "secret",
                            "summary": [{"type": "summary_text", "text": "Provider-disclosed summary"}]}, final],
                "usage": {"input_tokens": 89, "output_tokens": 13, "total_tokens": 102,
                          "input_tokens_details": {"cached_tokens": 18},
                          "output_tokens_details": {"reasoning_tokens": 5}}})

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    from core.conversation_framework.owner import ConversationFramework
    from core.conversation_framework.contracts import FrameworkActor

    def framework_factory(*, roots, model_options, tool_options):
        return ConversationFramework(roots.data_root.parent / "codex-conversations", resolve_actor=lambda: FrameworkActor(
            subject_id="local-test", workspace_id="fixture", core_admin=True),
            model_options=model_options, tool_options=tool_options)

    runtime._interactive_framework_factory = framework_factory

    def call(op, payload):
        result = _call(runtime, op, payload)
        assert result.failure is None, (op, result.failure, runtime._request_failure_diagnostics.recent(limit=2))
        return result.completed

    try:
        runtime.start()
        _configure(runtime, call, provider.server_port, responses=True)
        scope = _scope(call, "Stream fixture")
        turn = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "first"})
        cursor, revision, events = 0, 0, []
        live_item = None
        for _ in range(12):
            page = call("llm.interactive.events.read", {**scope, "wait_ms": 500,
                "after_sequence": cursor, "after_live_revision": revision})
            cursor, revision = page["next_sequence"], page["live_revision"]
            events.extend(page["events"])
            if page["live_items"]:
                [live_item] = page["live_items"]
                break
        assert live_item and live_item["text"] == "Reading " and live_item["channel"] == "commentary"
        [in_flight] = _segments(events)
        assert in_flight["kind"] == "model" and in_flight["state"] == "open"
        assert in_flight["start_offset_ms"] is None and in_flight["duration_ms"] is None
        assert not any(event["kind"] == "item.completed" and event["payload"]["item_id"] == live_item["item_id"]
                       for event in events)
        release.set()
        for _ in range(8):
            page = call("llm.interactive.events.read", {**scope, "wait_ms": 500,
                "after_sequence": cursor, "after_live_revision": revision})
            cursor, revision = page["next_sequence"], page["live_revision"]
            events.extend(page["events"])
            if any(event["kind"] == "item.completed" and event["payload"]["item_id"] == live_item["item_id"]
                   for event in events):
                break
        [committed] = [event["payload"] for event in events if event["kind"] == "item.completed"
                       and event["payload"]["item_id"] == live_item["item_id"]]
        assert committed["text"] == "Reading the example." and committed["channel"] == "commentary"
        assert not any(event["kind"] == "item.completed" and event["payload"].get("channel") == "final_answer"
                       for event in events)
        send_terminal.set()
        terminal = None
        for _ in range(12):
            page = call("llm.interactive.events.read", {**scope, "wait_ms": 500,
                "after_sequence": cursor, "after_live_revision": revision})
            cursor, revision = page["next_sequence"], page["live_revision"]
            events.extend(page["events"])
            terminal = next((event["payload"]["state"] for event in events if event["kind"] == "turn.state"
                             and event["payload"]["state"] in {"completed", "failed", "unknown"}), None)
            if terminal is not None:
                break
        assert page["live_items"] == [] and len(model_wires) == 1
        assert [event["sequence"] for event in events] == list(range(1, cursor + 1))
        rows = [event["payload"] for event in events if event["kind"] == "item.completed"]
        assert [row for row in rows if row["item_id"] == live_item["item_id"]] == [committed]
        if ending != "completed":
            assert terminal in {"failed", "unknown"}
            if ending == "partial_only":
                assert rows[-1]["channel"] == "partial_answer" and rows[-1]["complete"]
            elif ending in {"truncated", "phase_conflict"}:
                assert all(row.get("complete") is False for row in rows[2:])
            else:
                assert [row["item_type"] for row in rows] == ["user_message", "assistant_message"]
            if ending in {"commentary_only", "partial_only"}:
                assert terminal == "failed" and events[-1]["payload"]["code"] == "llm.interactive.final_reply_missing"
                assert "final_item_id" not in events[-1]["payload"] and events[-1]["payload"]["continuable"]
            return
        assert terminal == "completed"
        [usage] = [event["payload"] for event in events if event["kind"] == "model.usage"]
        assert usage["turn_id"] == turn["turn_id"] and usage["total_tokens"] == 102
        assert usage["input_tokens"] == 89 and usage["output_tokens"] == 13
        assert usage["cached_input_tokens"] == 18 and usage["reasoning_output_tokens"] == 5
        assert 0 <= usage["first_token_ms"] <= usage["elapsed_ms"]
        assert usage["decode_ms"] is None
        opened, closed = _segments(events)
        assert opened == in_flight and closed["segment_id"] == opened["segment_id"]
        assert closed["model_step_id"] == usage["step_id"] and closed["outcome"] == "succeeded"
        assert abs(closed["duration_ms"] - usage["elapsed_ms"]) <= 1  # Independent ms rounding.
        assert [row["item_type"] for row in rows] == ["user_message", "assistant_message", "reasoning", "assistant_message"]
        assert rows[1]["item_id"] == live_item["item_id"] == item_id(usage["step_id"], 0)
        assert rows[1]["channel"] == "commentary" and rows[3]["channel"] == "final_answer"
        assert "secret" not in json.dumps(events) and "provider-private" not in json.dumps(events)
        followup = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "next"})
        _until_terminal(call, scope, followup["turn_id"], "completed")
        assert len(model_wires) == 2
    finally:
        release.set()
        send_terminal.set()
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)


def test_real_queue_mutations_interrupt_pause_and_manual_activation(tmp_path):
    release = Event()
    entered = Event()
    inputs = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            prompt = wire["messages"][-1]["content"]
            inputs.append(prompt)
            if prompt == "hold":
                entered.set()
                assert release.wait(10)
            data = json.dumps({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            try:
                self.wfile.write(data)
            except ConnectionError:
                pass

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    from core.conversation_framework.owner import ConversationFramework
    from core.conversation_framework.contracts import FrameworkActor

    def framework_factory(*, roots, model_options, tool_options):
        return ConversationFramework(roots.data_root.parent / "codex-queue", resolve_actor=lambda: FrameworkActor(
            subject_id="local-test", workspace_id="fixture", core_admin=True),
            model_options=model_options, tool_options=tool_options)

    runtime._interactive_framework_factory = framework_factory

    def call(op, payload, *, failure=None):
        result = _call(runtime, op, payload)
        assert result.failure == (None if failure is None else (failure, False)), (op, result.failure)
        return result.completed

    try:
        runtime.start()
        _configure(runtime, call, provider.server_port)
        scope = _scope(call, "Queue fixture")

        def turn(action, **fields):
            return call("llm.interactive.turn." + action, {**scope, "request_id": uuid4().hex, **fields})

        def queue(action, **fields):
            return call("llm.interactive.queue." + action, {**scope, **fields})

        held = turn("start", text="hold")
        assert entered.wait(5)
        a, b, c = (turn("queue", text=value) for value in ("A", "B", "C"))
        reorder = {"request_id": uuid4().hex, "expected_revision": c["revision"],
                   "entry_ids": [b["entry_id"], c["entry_id"], a["entry_id"]]}
        reordered = queue("reorder", **reorder)
        assert queue("reorder", **reorder) == reordered
        assert queue("receipt", request_id=reorder["request_id"]) == {"receipt": reordered}
        call("llm.interactive.queue.remove", {**scope, "request_id": uuid4().hex,
             "expected_revision": c["revision"], "entry_id": b["entry_id"]}, failure="llm.interactive.queue_conflict")
        update = queue("update", request_id=uuid4().hex, expected_revision=reordered["revision"],
                       entry_id=c["entry_id"], text="C edited")
        removed = queue("remove", request_id=uuid4().hex, expected_revision=update["revision"], entry_id=a["entry_id"])
        call("llm.interactive.queue.start", {**scope, "request_id": uuid4().hex,
             "expected_revision": removed["revision"]}, failure="llm.interactive.turn_busy")
        turn("interrupt", expected_turn_id=held["turn_id"], expected_turn_epoch=held["turn_epoch"])
        release.set()
        events = _until_terminal(call, scope, held["turn_id"], "interrupted")
        paused = queue("list")
        assert paused["paused"] and [item["text"] for item in paused["entries"]] == ["B", "C edited"]
        assert inputs == ["hold"]
        normal = turn("start", text="independent")
        _until_terminal(call, scope, normal["turn_id"], "completed")
        assert queue("list") == paused and inputs == ["hold", "independent"]
        start = {"request_id": uuid4().hex, "expected_revision": paused["revision"], "entry_id": c["entry_id"]}
        activated = queue("start", **start)
        assert activated["turn_id"] == c["turn_id"] and queue("start", **start) == activated
        terminal = _until_terminal(call, scope, b["turn_id"], "completed")
        assert inputs == ["hold", "independent", "C edited", "B"]
        assert queue("list")["entries"] == [] and queue("receipt", request_id=c["request_id"]) == {"receipt": c}
        assert all("_entry" not in event["payload"] for event in events)
        waits = [fact for fact in _segments(terminal) if fact["kind"] == "queue"]
        for receipt, outcome in ((a, "removed"), (b, "activated"), (c, "activated")):
            opened, closed = (fact for fact in waits if fact["queue_entry_id"] == receipt["entry_id"])
            assert opened["state"] == "open" and closed["outcome"] == outcome
            assert opened["segment_id"] == closed["segment_id"] and closed["duration_ms"] >= 0
    finally:
        release.set()
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)


def test_manual_and_pressure_compaction_use_the_same_real_attempt_and_keep_source(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.agent_runtime.context import _SOURCE_PREFIX, _SUMMARY_PREFIX

    requests = []
    reject_summary = Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            messages = wire["messages"]
            compact = len(messages) >= 2 and messages[1]["role"] == "user" and (
                isinstance(messages[1]["content"], str) and messages[1]["content"].startswith(_SOURCE_PREFIX))
            requests.append((compact, wire))
            if compact and reject_summary.is_set():
                self.send_error(503)
                return
            if compact:
                assert "tools" not in wire and "response_format" not in wire
            text = "Delivery was not authorized; actual delivery is unknown." if compact else "Accepted fixture message."
            body = json.dumps({"choices": [{"message": {"content": text}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    from core.conversation_framework.owner import ConversationFramework
    from core.conversation_framework.contracts import FrameworkActor

    def framework_factory(*, roots, model_options, tool_options):
        return ConversationFramework(roots.data_root.parent / "codex-compaction", resolve_actor=lambda: FrameworkActor(
            subject_id="local-test", workspace_id="fixture", core_admin=True),
            model_options=model_options, tool_options=tool_options, plugin_data_root=roots.data_root.parent / "plugin-catalog")

    runtime._interactive_framework_factory = framework_factory

    def call(op, payload):
        result = _call(runtime, op, payload)
        assert result.failure is None, (op, result.failure)
        return result.completed

    try:
        runtime.start()
        _configure(runtime, call, provider.server_port)
        scope = _scope(call, "Compact fixture")

        def compact(state, *, without_plugins=False):
            payload = {**scope, "request_id": uuid4().hex}
            flag = {"without_plugins": True} if without_plugins else {}
            receipt = call("llm.interactive.context.compact", {**payload, **flag})
            assert receipt.get("without_plugins", False) == without_plugins
            events = _until_terminal(call, scope, receipt["turn_id"], state)
            assert call("llm.interactive.context.receipt", payload) == {"receipt": receipt}
            assert not any(row["kind"] == "item.completed" and row["payload"]["turn_id"] == receipt["turn_id"]
                           and row["payload"]["item_type"] == "user_message" for row in events)
            return events, receipt

        events, receipt = compact("completed")
        assert not requests and events[-1]["payload"].get("code") == "llm.interactive.no_compaction_required"
        for step in range(6):
            turn = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex,
                "text": str(step) + ":" + "payload " * 1500})
            events = _until_terminal(call, scope, turn["turn_id"], "completed")
        auto = [event for event in events if event["kind"] == "compaction.state" and event["payload"]["state"] == "completed"]
        assert auto and any(compact for compact, _ in requests)
        reporting_rule = "whether an action took place, say that is unknown"
        handoff = {"role": "user", "content": _SUMMARY_PREFIX + "Delivery was not authorized; actual delivery is unknown."}
        resumed = False
        for is_summary, wire in requests:
            system, *body = wire["messages"]
            assert system["role"] == "system"
            if is_summary:
                assert reporting_rule not in system["content"]
                continue
            assert reporting_rule in system["content"]
            if handoff in body:
                resumed = True
                assert body.count(handoff) == 1
                assert body[-1]["role"] == "user" and "payload " in body[-1]["content"]
        assert resumed
        before = len(requests)
        from core.yichen_llm_workbench.v2.plugins import catalog as plugin_catalog

        def fault(*args, **kwargs):
            raise OSError("plugin commit outcome unknown")

        owner = runtime._interactive_framework
        with monkeypatch.context() as patch:
            patch.setattr(plugin_catalog, "_atomic_write_bytes", fault)
            with pytest.raises(plugin_catalog.PluginPackageError, match="plugin_result_unknown"):
                owner._plugins._catalog.commit()
        missing = {**scope, "request_id": uuid4().hex}
        for op, payload in (("llm.interactive.turn.start", {**missing, "text": "not yet"}),
                            ("llm.interactive.context.compact", missing)):
            assert _call(runtime, op, payload).failure == ("conversation.framework.plugin_catalog_unavailable", False)
        assert len(requests) == before
        bypass = {**scope, "request_id": uuid4().hex, "text": "explicit bypass", "without_plugins": True}
        sent = call("llm.interactive.turn.start", bypass)
        assert sent["without_plugins"] is True
        _until_terminal(call, scope, sent["turn_id"], "completed")
        assert call("llm.interactive.turn.start", bypass) == sent
        assert _call(runtime, "llm.interactive.turn.start", {**bypass, "without_plugins": False}).failure == (
            "llm.interactive.request_conflict", False)
        assert len(requests) == before + 1
        assert requests[-1][1]["messages"][-1]["content"] == "explicit bypass"
        before = len(requests)
        reject_summary.set()
        events, receipt = compact("failed", without_plugins=True)
        assert len(requests) == before + 1 and requests[-1][0] is True
        assert not any(event["kind"] == "compaction.state" and event["payload"].get("turn_id") == receipt["turn_id"]
                       and event["payload"]["state"] == "completed" for event in events)
        assert len([row for row in events if row["kind"] == "item.completed" and row["payload"]["item_type"] == "user_message"]) == 7
        assert [row["sequence"] for row in events] == list(range(1, len(events) + 1))
        assert all(not row["payload"] for row in events if row["kind"] == "rollout.compacted")
        reject_summary.clear()
        events, receipt = compact("completed", without_plugins=True)
        assert any(event["kind"] == "model.usage" and event["payload"]["kind"] == "compaction"
                   and event["payload"]["turn_id"] == receipt["turn_id"] and event["payload"]["total_tokens"] == 14
                   for event in events)
        compacted = [fact for fact in _segments(events) if fact["kind"] == "compaction"
                     and fact["turn_id"] == receipt["turn_id"]]
        opened, closed = compacted
        assert opened["model_step_id"] == closed["model_step_id"] and closed["outcome"] == "succeeded"
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)


def test_native_project_engineering_uses_existing_gateway_and_real_file(tmp_path, monkeypatch):
    from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_DIALOG_ROUTE, NATIVE_INVOKE
    from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS, is_engineering_tool_ref
    from core.shared.sequence_skill_wire import SKILL_OPERATION, SKILL_ROUTE
    from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
    from core.yichen_llm_workbench.v2.browser_service_transport import (
        BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE,
    )
    from core.yichen_llm_workbench.v2.sequence_external_transport import SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE

    directory = tmp_path / "external-project"
    directory.mkdir()
    target = directory / "note.txt"
    original = b"exact local engineering text"
    updated = "verified edit"
    target.write_bytes(original)
    read_ref = next(item.ref for item in ENGINEERING_TOOLS.values() if item.action == "read_text")
    write_ref = next(item.ref for item in ENGINEERING_TOOLS.values() if item.action == "write_text")
    tool_results = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            previous = wire["messages"][-1]
            if previous["role"] == "tool":
                tool_results.append(previous["content"])
                assert (original.decode() if len(tool_results) == 1 else "sha256") in previous["content"]
                message, reason = {"content": "Confirmed."}, "stop"
            else:
                read = previous["content"] == "read current project file"
                name = "wb_" + hashlib.sha256((read_ref if read else write_ref).encode()).hexdigest()[:32]
                assert any(tool["function"]["name"] == name for tool in wire["tools"])
                args = {"path": "note.txt"}
                if not read:
                    args.update(content=updated, expected_sha256=hashlib.sha256(original).hexdigest())
                message, reason = {"content": "", "tool_calls": [{"type": "function", "id": "read_exact" if read else "write_exact",
                    "function": {"name": name, "arguments": json.dumps(args)}}]}, "tool_calls"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    identity = {"owner_person_id": "local-person", "subject_id": "native-engineering-fixture",
                "workspace_id": "fixture", "identity_epoch": "fixture-session"}

    def gateway(*, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (SKILL_ROUTE, SKILL_OPERATION):
            assert payload == {"kind": "offer", "scope": {**identity, **scope, "owner_epoch": row["owner_epoch"]}}
            return {"state": "available", "offers": []}
        if (parent_request_id, operation) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION):
            assert payload["kind"] == "discover"
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (SEQUENCE_CONTROL_ACCESS, SEQUENCE_CONTROL_ACCESS):
            assert payload.keys() == {"scope", "resource"} and payload["resource"] in {"schedule", "guide", "conversation"}
            assert payload["scope"] == {**identity, **scope, "owner_epoch": row["owner_epoch"]}
            raise SidecarHostGatewayError("conversation.framework.beichen_control_denied")
        if (parent_request_id, operation) == (CONVERSATION_BROWSER_HOST_ROUTE, BROWSER_SERVICE_HOST_OPERATION):
            assert payload["conversation_scope"] == {**identity, **scope, "owner_epoch": row["owner_epoch"]}
            if payload["kind"] == "sequence_visibility":
                if payload.keys() == {"kind", "conversation_scope"}:
                    return {"state": "unavailable"}
                assert payload.keys() == {"kind", "conversation_scope", "kind_group"}
                assert payload["kind_group"] == "engineering"
                return {"state": "current", "availability_revision": 1}
            assert payload["kind"] == "sequence_engineering_observation"
            assert payload.keys() == {"kind", "conversation_scope", "observation"}
            assert payload["observation"]["package_id"] == "workbench.engineering"
            return {"state": "observed"}
        assert (parent_request_id, operation) == (NATIVE_DIALOG_ROUTE, NATIVE_CALLBACK)
        assert payload == {**identity, "action": "directory.select", "payload": {}}
        assert 0 < timeout_seconds <= 90
        return {"path": str(directory)}

    monkeypatch.setattr(runtime._host_gateway, "request", gateway)

    def call(op, payload):
        result = _call(runtime, op, payload)
        assert result.failure is None, (op, result.failure)
        return result.completed

    def native(op, payload):
        return call(NATIVE_INVOKE, {**identity, "operation": op, "payload": payload})

    try:
        runtime.start()
        _configure(runtime, call, provider.server_port)
        proof = native("conversation.framework.project.directory.select", {"request_id": uuid4().hex})
        project = native("conversation.framework.project.create", {"mutation_id": uuid4().hex, "title": "Engineering fixture",
            "directory_selection_ref": proof["directory_selection_ref"]})["project"]
        row = native("conversation.framework.session.create", {"mutation_id": uuid4().hex, "title": "Engineering turn",
            "project_id": project["project_id"], "permission_mode": "user_approval"})["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

        def start(text):
            return native("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": text})

        read = start("read current project file")
        _until_terminal(native, scope, read["turn_id"], "completed")
        assert len(tool_results) == 1 and target.read_bytes() == original
        routes = runtime._host._assembly.composition.route_registry._routes.values()
        assert all(not any(is_engineering_tool_ref(ref) for ref in route.capability.allowed_tool_refs) for route in routes)
        write = start("write exact revision")
        pending = _until_terminal(native, scope, write["turn_id"], "waiting_approval")
        assert target.read_bytes() == original and len(tool_results) == 1
        [approval] = [event["payload"] for event in pending if event["kind"] == "approval.requested"
                      and event["payload"].get("turn_id") == write["turn_id"]]
        waiting = [fact for fact in _segments(pending) if fact["turn_id"] == write["turn_id"]]
        assert all(fact["kind"] != "tool" for fact in waiting)
        [approval_open] = [fact for fact in waiting if fact["kind"] == "approval"]
        assert approval_open["state"] == "open" and approval_open["approval_id"] == approval["approval_id"]
        native("conversation.framework.approval.resolve", {**scope, "decision": "approve", **{
            key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")}})
        events = _until_terminal(native, scope, write["turn_id"], "completed")
        assert target.read_text(encoding="utf-8") == updated and len(tool_results) == 2
        facts = [fact for fact in _segments(events) if fact["turn_id"] == write["turn_id"]]
        [approval_closed] = [fact for fact in facts if fact["kind"] == "approval" and fact["state"] != "open"]
        tool_open, tool_closed = (fact for fact in facts if fact["kind"] == "tool")
        assert approval_closed["segment_id"] == approval_open["segment_id"] and approval_closed["outcome"] == "approved"
        assert tool_closed["tool_effect_id"] != tool_closed["tool_attempt_id"]
        assert tool_open["segment_id"] == tool_closed["segment_id"] and tool_closed["outcome"] == "succeeded"
        assert tool_closed["start_offset_ms"] >= approval_closed["end_offset_ms"]
        assert any(event["kind"] == "tool.state" and event["payload"]["effect_id"] == tool_closed["tool_effect_id"]
                   for event in events)
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)


def test_deepseek_private_tool_history_cold_resume_and_delete(tmp_path, monkeypatch):
    from core.conversation_framework.contracts import FrameworkActor, ToolCapability
    from core.conversation_framework.owner import ConversationFramework
    from core.yichen_llm_workbench.v2.agent_runtime import provider_items
    from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
    from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

    directory = tmp_path / "private-owner"
    current_actor = FrameworkActor(subject_id="private-owner", workspace_id="fixture", core_admin=True)
    observed = []
    approved_effects = []
    rejected = "provider-private-rejected-reasoning"
    raw = "provider-private-raw-reasoning"
    complete = "provider-private-completed-reasoning"

    # The same adapter path is exercised against localhost without opening
    # a real account or accepting protocol opt-in from the renderer.
    monkeypatch.setattr(provider_items, "deepseek_protocol", lambda channel: channel.provider_id == "deepseek")
    from core.yichen_llm_workbench.v2.agent_runtime import runtime as turn_runtime
    monkeypatch.setattr(turn_runtime, "deepseek_protocol", provider_items.deepseek_protocol)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            observed.append(wire)
            if len(observed) <= 2:
                [tool] = wire["tools"]
                invalid = len(observed) == 1
                message, reason = {"content": "", "reasoning_content": rejected if invalid else raw,
                    "tool_calls": [{"type": "function", "id": "call_rejected" if invalid else "call_private",
                    "function": {"name": tool["function"]["name"],
                    "arguments": json.dumps({"action": "read_guide", "chart_type": 2 if invalid else "reading"})}}]}, "tool_calls"
            else:
                message, reason = {"content": "Accepted.", "reasoning_content": complete}, "stop"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()

    def policy(_actor, _scope, ref, arguments):
        approved_effects.append((ref, arguments))
        return ToolCapability("covered")

    def factory(*, roots, model_options, tool_options):
        return ConversationFramework(directory, resolve_actor=lambda: current_actor, model_options=model_options,
            tool_options=lambda: tuple(ref for ref in tool_options() if ref == DATA_CHART_DESCRIPTOR_REF), policy_capability=policy)

    first_runtime, _, *_ = _runtime(tmp_path, configured=False)
    active = first_runtime
    first_runtime._host_factory = prepare_workbench_v2_production_host
    first_runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    first_runtime._interactive_framework_factory = factory

    def call(op, payload):
        result = _call(active, op, payload)
        assert result.failure is None, (op, result.failure, active._request_failure_diagnostics.recent(limit=3))
        return result.completed

    try:
        active.start()
        _configure(active, call, provider.server_port, adapter="deepseek")
        scope = _scope(call, "Cold reasoning fixture")
        first = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "read the guide"})
        page = _until_terminal(call, scope, first["turn_id"], "completed")
        assert len(observed) == 3 and all(value not in json.dumps(page) for value in (rejected, raw, complete))
        assert observed[1]["messages"][1:] == observed[0]["messages"][1:]
        assert "Workbench did not execute any tool call" in observed[1]["messages"][0]["content"]
        assert observed[2]["messages"][0] == observed[1]["messages"][0]
        assert [message.get("reasoning_content") for message in observed[2]["messages"] if message["role"] == "assistant"] == [raw]
        assert rejected not in json.dumps(observed) and "call_rejected" not in json.dumps(observed)
        assert raw not in json.dumps(active._interactive_framework._history.read(scope["conversation_id"]).events)
        private = directory / "provider_protocol" / scope["conversation_id"] / "events.jsonl"
        private_events = private.read_text(encoding="utf-8")
        assert raw in private_events and rejected not in private_events
        from core.yichen_llm_workbench.v2.conversations.provider_protocol import ProviderProtocolRecords
        protocol = active._interactive_framework._provider_protocol
        material_entries = protocol.history.read(scope["conversation_id"]).events
        lookup_ids = tuple(event["payload"]["item_id"] for event in material_entries)
        assert isinstance(protocol, ProviderProtocolRecords)
        assert protocol.read(scope["conversation_id"], route="b" * 64, authority="c" * 64, item_ids=lookup_ids) == {}
        first_runtime.stop()
        active = WorkbenchV2SidecarRuntime(first_runtime._roots, session_token="s" * 64, host_gateway=SidecarHostGateway(),
            _host_factory=prepare_workbench_v2_production_host, _ocr_task_manager_factory=WorkbenchOcrTaskManager,
            interactive_framework_factory=factory, _isolated_test_provider=True)
        publish_fixture_channels(active, before_start=True)
        active.start()
        assert len(observed) == 3
        second = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "continue after restart"})
        _until_terminal(call, scope, second["turn_id"], "completed")
        assert "Workbench protocol feedback" not in observed[3]["messages"][0]["content"]
        [call_row, final_row] = [message for message in observed[3]["messages"] if message["role"] == "assistant"]
        assert call_row["reasoning_content"] == raw and final_row["reasoning_content"] == complete
        assert len([row for row in observed[3]["messages"] if row["role"] == "tool"]) == 1
        assert len(approved_effects) == 2  # initial policy + exact final dispatch, not historical replay
        current_actor = FrameworkActor(subject_id="different-owner", workspace_id="fixture", core_admin=True)
        denied_scope = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "fresh identity"})
        _until_terminal(call, scope, denied_scope["turn_id"], "completed")
        assert raw not in json.dumps(observed[-1]) and complete not in json.dumps(observed[-1])
        receipt = call("conversation.framework.session.list", {"project_id": scope["project_id"]})["sessions"][0]
        call("conversation.framework.session.delete", {**scope, "mutation_id": uuid4().hex,
             "expected_revision": receipt["revision"], "expected_owner_epoch": receipt["owner_epoch"]})
        assert not private.exists()
    finally:
        try:
            active.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)


def _until_terminal(call, scope, turn, state):
    cursor = 0
    events = []
    deadline = monotonic() + 15
    while monotonic() < deadline:
        page = call("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
        events.extend(page["events"])
        cursor = page["next_sequence"]
        if any(event["kind"] == "turn.state" and event["payload"]["turn_id"] == turn
               and event["payload"]["state"] == state for event in events):
            return events
    raise AssertionError(events[-10:])


def _configure(runtime, call, port, *, responses=False, adapter="openai"):
    controls = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
    providers = call("llm.management.providers.snapshot", {"schema_version": "2.0", "operation": "llm.management.providers.snapshot"})
    setup = _put_provider_payload()
    setup["expected_revision"] = providers["catalog_revision"]
    setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                             credential_value="codex-fixture-key")
    draft = setup["mutation"]["channel"]
    draft.update(adapter=adapter, provider_id=adapter, base_url=f"http://127.0.0.1:{port}/v1", auth_kind="bearer", options={
        "api_variant": "responses" if responses else "openai_chat_completions",
        **({"workbench_interactive_responses_sse": True} if responses else {}),
    })
    apply_fixture_channel(runtime, setup)
    result = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
        "caller_idempotency_key": "codex-fixture-model", "expected_settings_revision": controls["settings"]["settings_revision"],
        "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})
    assert result["disposition"] == "applied"


def _scope(call, title):
    row = call("conversation.framework.session.create", {"mutation_id": uuid4().hex, "project_id": None,
                                                         "title": title})["session"]
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
