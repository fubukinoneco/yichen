"""Model input references never replace stored observations, permissions or actions."""

from copy import deepcopy
import hashlib
import json
from types import SimpleNamespace

import pytest

from core.conversation_framework.design_documents import DESIGN_REFS
from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, InteractiveToolCall, tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.context import (
    RolloutEntry, RolloutRef, RolloutSnapshot, _EXCHANGE_PREFIX, _FALLBACK_RESULT, exchange_projection,
)
from core.yichen_llm_workbench.v2.agent_runtime.provider_items import PRIVATE_ITEM_ID, PRIVATE_REASONING_COST
from core.yichen_llm_workbench.v2.agent_runtime.tool_replay import project_tool_replays


REFS = {action: ref for ref, action in DESIGN_REFS.items()} | {tool.action: ref for ref, tool in ENGINEERING_TOOLS.items()}
BODY = 'line "one"\nsecond line\n' * 130
FILE = {"file_id": "a" * 32, "revision": 1, "page_count": 2, "format": "docx"}
PAGE = {"title": "lesson", "body": BODY}


def pair(action, call_id, arguments, result, *, native=True, **overrides):
    call = InteractiveToolCall(REFS[action], tool_function_name(REFS[action]), arguments, call_id)
    output = {"outcome_known": True, "executed": True, "effect": not action.startswith("read_"),
              "result": result, **overrides}
    return InteractiveCodec.tool_exchange(SimpleNamespace(native=native), call, "", output)


def create(**kw):
    return pair("create_file", "put", {"pages": [PAGE, {"title": "short", "body": "ok"}]}, {"file": FILE}, **kw)


def read(name="get", *, file=FILE, page=PAGE, start=1, **kw):
    return pair("read_pages", name, {"file_id": file["file_id"], "expected_revision": file["revision"],
        "start_page": start, "page_count": 1}, {"file": file, "pages": [page], "start_page": start, "next_page": 2,
        "write_token": "b" * 32}, **kw)


@pytest.mark.parametrize("native", [True, False])
def test_current_request_references_only_visible_exact_text(native):
    raw = create(native=native) + read(native=native) + read("again", native=native)
    if native:
        raw[0].update({PRIVATE_ITEM_ID: "c" * 32, PRIVATE_REASONING_COST: 2447})
    original = deepcopy(raw)
    projected = project_tool_replays(raw, None, structured_tail=0 if native else len(raw))
    assert raw == original and projected[:3] == original[:3]
    for i in (3, 5):
        result = json.loads(projected[i]["content"].removeprefix(_FALLBACK_RESULT))["result"]
        assert result["file"] == FILE and result["next_page"] == 2 and result["write_token"] == "b" * 32
        page = result["pages"][0]
        assert page["title"] == "lesson" and "body" not in page
        ref = page["body_same_as"]
        assert ref["sha256"] == hashlib.sha256(BODY.encode()).hexdigest()
        assert ref["earlier"] == "create_file.arguments.pages[0].body"
        if native:
            assert ref["call_id"] == "put" and projected[i]["tool_call_id"] == original[i]["tool_call_id"]
    # After compaction the first remaining read must supply the original body.
    restored = project_tool_replays(raw[2:], None, structured_tail=0 if native else 4)
    assert restored[:2] == raw[2:4] and "read_pages.result.pages[0].body" in restored[-1]["content"]
    if not native:
        assert project_tool_replays(raw, None) == raw


def test_authorized_history_not_user_imitation_or_superseded_scope():
    def entry(number, message, kind="exchange", revision="current"):
        return RolloutEntry(RolloutRef((number,), "0" * 64, None, kind, authority_revision=revision), message)

    source, result = exchange_projection(create()), exchange_projection(read())
    snapshot = RolloutSnapshot(entries=(entry(1, source), entry(2, result)), authority_revision="current")
    wire = project_tool_replays(snapshot.messages(), snapshot)
    assert wire[0] == source and wire[1]["content"].startswith(_EXCHANGE_PREFIX)
    assert "body_same_as" in wire[1]["content"] and "body_same_as" not in result["content"]
    for fake in (entry(1, source, kind="user"), entry(1, source, revision="other")):
        other = RolloutSnapshot(entries=(fake, entry(2, result)), authority_revision="current")
        assert project_tool_replays(other.messages(), other) == list(other.messages())
    assert project_tool_replays([result], snapshot) == [result]


def test_only_matching_revision_of_updated_page_is_referenced():
    file = {**FILE, "revision": 2}
    update = pair("write_pages", "replace", {"file_id": file["file_id"], "expected_revision": 1,
        "start_page": 2, "pages": [PAGE]}, {"file": file})
    messages = update + read("one", file=file) + read("two", file=file, start=2)
    projected = project_tool_replays(messages, None)
    assert projected[:-1] == messages[:-1]
    assert "write_pages.arguments.pages[0].body" in projected[-1]["content"]


@pytest.mark.parametrize("other", [
    read(file={**FILE, "revision": 2}), read(file={**FILE, "file_id": "e" * 32}), read(start=2),
    read(page={**PAGE, "body": BODY + " "}), read(page={**PAGE, "title": "changed"}),
    read(executed=False), read(outcome_known=False), read(error="denied"), read("put"),
])
def test_changed_or_unconfirmed_exchange_keeps_all_text(other):
    messages = create() + other
    assert project_tool_replays(messages, None) == messages


def test_complete_engineering_file_references_do_not_cross_path_digest_or_page_boundaries():
    identity = {"path": "note.txt", "relative_file": "note.txt", "size_bytes": len(BODY.encode()),
                "sha256": hashlib.sha256(BODY.encode()).hexdigest()}
    write = pair("write_text", "write", {"path": "note.txt", "content": BODY, "expected_sha256": None},
                 {**identity, "created": True})
    data = {**identity, "content": BODY, "start_line": 1, "next_start_line": None}
    for change in ({"sha256": "f" * 64}, {"relative_file": "other.txt"}, {"next_start_line": 30},
                   {"start_line": 2}, {"size_bytes": 1}, {"content": BODY[::-1]}, {"offset": 0}, {}):
        messages = write + pair("read_text", "read", {"path": "note.txt"}, {**data, **change})
        projected = project_tool_replays(messages, None)
        if change:
            assert projected == messages
        else:
            actual = json.loads(projected[-1]["content"])["result"]
            assert "content" not in actual and actual["content_same_as"]["call_id"] == "write"
            assert actual["sha256"] == identity["sha256"] and messages[:3] == projected[:3]


@pytest.mark.parametrize("native", [True, False])
def test_generated_labels_only_are_removed_from_wire_schema(native):
    schema = {"type": "object", "required": ["file_id", "title"], "properties": {
        "file_id": {"title": "File Id", "type": "string", "description": "Exact lookup key"},
        "title": {"title": "Reader heading", "type": "string", "enum": ["Title", "Word"]},
        "object": {"type": "object", "default": {"title": "Object"}}}}
    item = SimpleNamespace(input_schema=deepcopy(schema), descriptor_ref=REFS["read_pages"], description="Read pages")
    codec = InteractiveCodec([item], native=native, responses=False, structured=True)
    system, options = codec.start()
    actual = (options["tools"][0]["function"] if native else json.loads(system.split("Available tools: ")[1])[0])
    assert item.input_schema == schema and actual["description"] == item.description
    del schema["properties"]["file_id"]["title"]
    assert actual["parameters"] == schema
