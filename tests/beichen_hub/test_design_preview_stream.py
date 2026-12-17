from __future__ import annotations

import json
import threading

import httpx
import pytest

from core import design_preview
from core.beichen_hub import furnace_private
from core.conversation_framework.design_documents import DesignCreateFile
from core.design_preview import DesignPreviewStream, validate_design_preview
from core.llm_core.contracts import Operation
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from tests.beichen_hub.test_furnace_private import _bind, _binding, _call, _finished, _mock_openai_wire, _row, _setup, _submit


_CREATE = tool_function_name("workbench.common.design-create-file.v1")
_WRITE = tool_function_name("workbench.common.design-write-pages.v1")
_OTHER = tool_function_name("workbench.common.design-read-pages.v1")
_SELECTION_REF = "a1" * 16
_CREATE_ARGS = (
    '{"selection_ref":"' + _SELECTION_REF + '","format":"pptx","title":"Unit \\u4e',
    '2d","pages":[{"title":"First","body":"Body \\ud83d',
    '\\ude00\\nFirst paragraph',
    '"},{"title":"Second","body":"Part ',
    'two"}]}',
)


def _frame(event):
    return ("data: " + (event if type(event) is str else json.dumps(event)) + "\n\n").encode()


def _source_frames(responses, name, *, finish=True):
    text = "Ordinary reply stays in its own stream."
    if responses:
        message = {"type": "message", "id": "msg", "role": "assistant", "phase": "commentary",
                   "content": [{"type": "output_text", "text": text}]}
        item = {"type": "function_call", "id": "fc", "call_id": "call", "name": name, "arguments": ""}
        before = [{"type": "response.output_item.added", "output_index": 0, "item": message},
                  {"type": "response.output_text.delta", "item_id": "msg", "output_index": 0, "delta": text},
                  {"type": "response.output_item.added", "output_index": 1, "item": item}]
        tool = [{"type": "response.function_call_arguments.delta", "output_index": 1, "item_id": "fc", "delta": value}
                for value in _CREATE_ARGS]
        completed = {**item, "arguments": "".join(_CREATE_ARGS)}
        after = [{"type": "response.output_item.done", "output_index": 1, "item": completed},
                 {"type": "response.completed", "response": {"status": "completed", "id": "resp", "output": [message, completed],
                  "usage": {"input_tokens": 5, "output_tokens": 7, "total_tokens": 12}}}]
    else:
        def chat(delta, finish_reason=None):
            return {"id": "chat", "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]}

        before = [chat({"role": "assistant", "content": text, "reasoning_content": "excluded reasoning"})]
        tool = [chat({"tool_calls": [{"index": 0, **({"id": "call", "type": "function"} if i == 0 else {}),
                 "function": {**({"name": name} if i == 0 else {}), "arguments": value}}]})
                for i, value in enumerate(_CREATE_ARGS)]
        after = [chat({}, "tool_calls"), {"id": "chat", "choices": [],
                 "usage": {"prompt_tokens": 5, "completion_tokens": 7, "total_tokens": 12}}, "[DONE]"]
    return before + tool[:1], tool[1:] + (after if finish else [])


def _tool(name):
    return {"name": name, "parameters": DesignCreateFile.model_json_schema()}


@pytest.mark.parametrize("responses", [False, True])
def test_private_design_preview_arrives_before_terminal_over_both_sse_protocols(tmp_path, monkeypatch, responses):
    monkeypatch.setattr(design_preview, "_SAMPLE_INTERVAL_NS", 0)
    monkeypatch.setattr(design_preview, "_SMALL_SAMPLE_INTERVAL_NS", 0)
    row = _row("a", endpoint="https://api.openai.com/v1", operations={Operation.CHAT}).model_copy(update={
        "provider_id": "openai", "options": {"api_variant": "responses" if responses else "openai_chat_completions"}})
    before, after = _source_frames(responses, _CREATE)
    release = threading.Event()
    requests = []

    class StagedBody(httpx.SyncByteStream):
        def __iter__(self):
            yield b"".join(map(_frame, before))
            assert release.wait(5), "the tail should wait for a read of the provisional preview"
            yield b"".join(map(_frame, after))

    def wire(request):
        requests.append(request)
        return httpx.Response(200, headers={"content-type": "text/event-stream"}, stream=StagedBody())

    _mock_openai_wire(monkeypatch, wire)
    owner, _, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [row], stub=False)
    try:
        binding = _binding("design-live-turn", kind="interactive", parent="design-window")
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        _submit(owner, binding, snapshot, "streamed-design", stream=True, tools=[_tool(_CREATE)])
        cursor, observed = 0, []
        for _ in range(10):
            view = _call(owner, binding, "read", snapshot_id=snapshot, attempt_id="streamed-design", cursor=cursor, wait_ms=250)
            assert not view["terminal"]
            cursor = view["next_cursor"]
            observed.extend(row["data"]["design_preview"] for row in view["events"] if "design_preview" in row["data"])
            if observed:
                break
        assert observed == [{"format": "pptx", "title": "Unit ", "page_number": 1, "page_title": "", "body": ""}]
        release.set()
        events, result = _finished(owner, binding, snapshot, "streamed-design")
        assert len(requests) == 1
        sent = json.loads(requests[0].content)
        assert sent["stream"] is True and "design_preview" not in sent
        assert requests[0].url.path == ("/v1/responses" if responses else "/v1/chat/completions")
        previews = [event["data"] for event in events if "design_preview" in event["data"]]
        assert all(event["type"] == "stream.delta" and set(event["data"]) == {"design_preview"}
                   for event in events if "design_preview" in event["data"])
        assert [(item["design_preview"]["page_number"], item["design_preview"]["body"]) for item in previews] == [
            (1, ""), (1, "Body "), (1, "Body \U0001f600\nFirst paragraph"), (2, "Part "), (2, "Part two")]
        assert all(validate_design_preview(item["design_preview"]) is not None for item in previews)
        assert _CREATE not in json.dumps(previews) and _SELECTION_REF not in json.dumps(previews)
        assert any("items" in row["data"] and "Ordinary reply" in json.dumps(row["data"]) for row in events)
        terminal = events[-1]
        assert terminal["type"] == "task.completed" and "design_preview" not in terminal["data"]
        assert terminal["data"]["tool_calls"] == [{"call_id": "call", "name": _CREATE,
            "arguments": DesignCreateFile.model_validate_json("".join(_CREATE_ARGS)).model_dump(),
            "provider_item_id": "fc" if responses else None}]
        assert terminal["usage"]["total_tokens"] == 12
        assert result["terminal_receipt"]["sequence"] == terminal["sequence"]
    finally:
        release.set()
        owner.close()
        gateway.stop()


@pytest.mark.parametrize(("kind", "declaration", "returned", "choice"), [
    ("task", _CREATE, _CREATE, {}),
    ("interactive", _OTHER, _CREATE, {}),
    ("interactive", _CREATE, _OTHER, {}),
    ("interactive", _CREATE, _CREATE, {"mode": "none"}),
])
def test_private_design_preview_requires_interactive_and_the_actual_tool(tmp_path, monkeypatch, kind, declaration, returned, choice):
    before, after = _source_frames(False, returned)
    _mock_openai_wire(monkeypatch, lambda _: httpx.Response(200, content=b"".join(map(_frame, before + after))))
    owner, _, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [_row("a")], stub=False)
    try:
        binding = _binding("other-turn", kind=kind)
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        _submit(owner, binding, snapshot, "no-preview", stream=True, tools=[_tool(declaration)], tool_choice=choice)
        events, _ = _finished(owner, binding, snapshot, "no-preview")
        assert all("design_preview" not in event["data"] for event in events)
        assert events[-1]["type"] == "task.completed"
        assert events[-1]["data"]["tool_calls"][0]["arguments"] == json.loads("".join(_CREATE_ARGS))
    finally:
        owner.close()
        gateway.stop()


@pytest.mark.parametrize("responses", [False, True])
def test_design_preview_does_not_project_a_multi_call_response(responses):
    from core.openai_wire import ChatStream, ResponsesStream

    rows = []
    preview = DesignPreviewStream(design_preview.DESIGN_PREVIEW_TOOL_NAMES, rows.append)
    assembler = (ResponsesStream if responses else ChatStream)(observe_tool_arguments=preview.feed)
    first, _ = _source_frames(responses, _CREATE)
    if responses:
        other = {"type": "response.output_item.added", "output_index": 2,
                 "item": {"id": "other", "type": "function_call", "name": _OTHER, "call_id": "other", "arguments": ""}}
        first.insert(-1, other)
    else:
        first[-1]["choices"][0]["delta"]["tool_calls"].append({"index": 1, "id": "other", "type": "function",
                                                               "function": {"name": _OTHER}})
    for line in assembler.iter_lines(map(_frame, first)):
        assembler.feed(line)
    assert rows == []


def test_design_preview_failure_retains_the_original_transport_result(tmp_path, monkeypatch):
    before, after = _source_frames(False, _CREATE, finish=False)
    requests = []

    def wire(request):
        requests.append(request)
        return httpx.Response(200, content=b"".join(map(_frame, before + after)))

    _mock_openai_wire(monkeypatch, wire)
    owner, _, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [_row("a")], stub=False)
    try:
        binding = _binding("interrupted-design", kind="interactive")
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        _submit(owner, binding, snapshot, "interrupted", stream=True, tools=[_tool(_CREATE)])
        events, _ = _finished(owner, binding, snapshot, "interrupted")
        assert len(requests) == 1 and any("design_preview" in row["data"] for row in events[:-1])
        assert events[-1]["type"] == "task.failed" and events[-1]["data"] == {}
        assert events[-1]["error"]["code"] == "furnace.result_unknown"
    finally:
        owner.close()
        gateway.stop()


def test_partial_design_write_keeps_call_boundaries_and_the_complete_page_number(monkeypatch):
    monkeypatch.setattr(design_preview, "_SAMPLE_INTERVAL_NS", 0)
    monkeypatch.setattr(design_preview, "_SMALL_SAMPLE_INTERVAL_NS", 0)
    assert design_preview.DESIGN_PREVIEW_TOOL_NAMES == {_CREATE, _WRITE}
    rows = []
    stream = DesignPreviewStream(design_preview.DESIGN_PREVIEW_TOOL_NAMES, rows.append)
    stream.feed(0, _WRITE, '{"file_id":"owner-file","pages":[{"body":"Lesson"}],"start_page":1', first=True)
    stream.feed(1, _OTHER, '{"title":"not a design call","pages":[{"body":"private"}]}', first=True)
    stream.feed(2, _CREATE, '{"title":"This producer did not observe the first chunk"}', first=False)
    assert not rows
    stream.feed(0, _WRITE, '3,"write_token":"private token"}', first=False)
    assert rows == [{"format": None, "title": "", "page_number": 13, "page_title": "", "body": "Lesson"}]
    stream.feed(2, _CREATE, '{"title":"Different call"}', first=True)
    stream.feed(0, _CREATE, '{"title":"not a new index"}', first=True)
    for name, invalid in (
        (_WRITE, '{"start_page":200,"pages":[{"title":"200"},{"title":"201"}]}'),
        (_CREATE, '{"pages":[{"body":{"token":"not a body string"}}]}'),
        (_CREATE, '{"pages":[{"body":"' + "x" * (64 * 1024)),
    ):
        DesignPreviewStream(design_preview.DESIGN_PREVIEW_TOOL_NAMES, rows.append).feed(0, name, invalid, first=True)
    assert len(rows) == 1


def test_design_preview_samples_growing_prefixes_instead_of_every_token(monkeypatch):
    rows, sample_times, clock = [], [], [0]
    parse = design_preview.from_json

    def counted(*args, **kwargs):
        sample_times.append(clock[0])
        return parse(*args, **kwargs)

    monkeypatch.setattr(design_preview, "from_json", counted)
    monkeypatch.setattr(design_preview, "monotonic_ns", lambda: clock[0])
    stream = DesignPreviewStream(design_preview.DESIGN_PREVIEW_TOOL_NAMES, rows.append)
    stream.feed(0, _CREATE, '{"title":"Heading","pages":[{"body":"A', first=True)
    for millisecond in range(1, 600, 5):
        clock[0] = millisecond * 1_000_000
        stream.feed(0, _CREATE, "a", first=False)
    assert sample_times == [0, 236_000_000, 476_000_000]
    assert [len(row["body"]) for row in rows] == [1, 49, 97]


def test_design_preview_shape_uses_utf8_bytes_and_limits_only_the_optional_lane(monkeypatch):
    preview = {"format": "docx", "title": "", "page_number": 1, "page_title": "", "body": "\u4e2d" * 4096}
    assert validate_design_preview(preview) == preview
    for bad in ({**preview, "body": preview["body"] + "x"}, {**preview, "body": "\ud800"},
                {**preview, "body": "\0"}, {**preview, "page_number": True}, {**preview, "title": "x" * 129},
                {**preview, "token": "only for tool"}, {**preview, "body": "\n\t"}):
        assert validate_design_preview(bad) is None

    owner = object.__new__(furnace_private.FurnacePrivateOwner)
    owner._condition = threading.Condition()
    attempt = furnace_private._Attempt("preview-limit", "snapshot")
    monkeypatch.setattr(furnace_private, "_MAX_EVENTS", 2)
    monkeypatch.setattr(furnace_private, "_MAX_DESIGN_PREVIEW_EVENTS", 1)
    with owner._condition:
        for _ in range(2):
            owner._append(attempt, {"type": "stream.delta", "data": {"design_preview": preview}}, design_preview=True)
        assert attempt.design_preview_events == 1 and attempt.event_bytes == 0
        for _ in range(2):
            owner._append(attempt, {"type": "stream.delta", "data": {"text": "ordinary"}})
        owner._append(attempt, {"type": "task.completed", "data": {}}, final=True)
    assert [event["sequence"] for event, _ in attempt.events] == [1, 2, 3, 4]
    assert attempt.terminal_receipt["sequence"] == 4
