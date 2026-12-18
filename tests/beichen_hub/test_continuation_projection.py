import json
from hashlib import sha256

import pytest

from core.beichen_hub import JsonPersonaStateStore, PromptManager, PromptingConfig
from core.beichen_hub.agent.continuation_projection import project_repeated_text
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.llm_core import ChatMessage, ContentPart, ToolCall

from .runtime_factories import message_event


TEXT = "Synthetic \u8bfb\u5199 content with CRLF.\r\n" * 96
FILE = "audit/readback.txt"


@pytest.fixture
def freeze(tmp_path):
    manager = PromptManager(config=PromptingConfig(), persona_store=JsonPersonaStateStore(tmp_path / "persona.json"))
    event = message_event("exact-readback")

    def make(*continuation, prior=()):
        return manager.freeze(
            root_event=event, trigger_event=event, run_id=new_run_id(),
            invocation_id=new_invocation_id(), prior_messages=prior, continuation_messages=continuation,
        )
    return make


def _tool_group(name, call_id, args, output, *, status="succeeded"):
    return [
        ChatMessage(role="assistant", tool_calls=[ToolCall(call_id=call_id, name=name, arguments=args)]),
        ChatMessage(role="tool", tool_call_id=call_id, content=[
            ContentPart(type="text", text=json.dumps({"status": status, "output": output}, ensure_ascii=False)),
        ]),
    ]


def _write(call_id="write", **receipt):
    return _tool_group(
        "engineering_fs_write_text", call_id, {"path": FILE, "content": TEXT},
        {"path": FILE, "size_bytes": len(TEXT.encode()), "created": True, **receipt},
    )


def _read(call_id="read", *, text=TEXT, path=FILE, args=None, status="succeeded", **receipt):
    return _tool_group(
        "engineering_fs_read_text", call_id, {"path": path, "max_lines": 100, **(args or {})},
        {"path": path, "content": text, "start_line": 1, "end_line": 96, "next_start_line": None,
         "limit_reached": False, "outcome": "complete", "size_bytes": len(text.encode()), **receipt},
        status=status,
    )


def _receipt(message):
    return json.loads(message.content[0].text)


def test_two_reads_reference_intact_write_without_changing_argument_or_receipts(freeze):
    raw = freeze(*_write(), *_read("first"), *_read("second"))
    projected = project_repeated_text(raw)
    assert projected is not raw
    assert projected.fixed_messages == raw.fixed_messages
    assert projected.capability_catalog == raw.capability_catalog
    assert projected.context == raw.context
    assert projected.continuation_messages[::2] == raw.continuation_messages[::2]
    assert raw.continuation_messages[0].tool_calls[0].arguments["content"] == TEXT
    assert projected.continuation_messages[1] == raw.continuation_messages[1]
    for before, after in zip(raw.continuation_messages[3::2], projected.continuation_messages[3::2], strict=True):
        assert after.tool_call_id == before.tool_call_id
        raw_receipt, wire_receipt = _receipt(before), _receipt(after)
        assert wire_receipt["status"] == raw_receipt["status"] == "succeeded"
        reference = wire_receipt["output"].pop("content_same_as")
        assert reference["tool_call_id"] == "write"
        assert reference["field"] == "arguments.content"
        assert reference["sha256"] == sha256(TEXT.encode()).hexdigest()
        assert raw_receipt["output"].pop("content") == TEXT
        assert wire_receipt["output"] == raw_receipt["output"]


def test_rebinding_after_compaction_never_leaves_a_reference_to_a_missing_source(freeze):
    raw = freeze(*_write(), *_read("first"), *_read("second"), *_read("third"))
    assert "content_same_as" in _receipt(project_repeated_text(raw).continuation_messages[3])["output"]
    retained = raw.model_copy(update={"continuation_messages": raw.continuation_messages[2:]})
    projected = project_repeated_text(retained).continuation_messages
    assert _receipt(projected[1])["output"]["content"] == TEXT
    for item in projected[3::2]:
        reference = _receipt(item)["output"]["content_same_as"]
        assert (reference["tool_call_id"], reference["field"]) == ("first", "output.content")


@pytest.mark.parametrize(
    ("write_changes", "read_changes"),
    [
        ({}, {"text": TEXT.replace("\r\n", "\n")}),
        ({}, {"text": TEXT.replace("Synthetic", "Different")}),
        ({}, {"size_bytes": len(TEXT.encode()) + 3}),  # Not the whole UTF-8 file (e.g. a stripped BOM).
        ({}, {"next_start_line": 97, "outcome": "limit_exceeded", "limit_reached": True}),
        ({}, {"args": {"start_line": 2}, "start_line": 2, "end_line": 97}),
        ({}, {"args": {"path": "audit/../audit/readback.txt"}}),
        ({}, {"path": "elsewhere/readback.txt"}),
        ({}, {"status": "uncertain"}),
        ({}, {"revision": "unknown-extension"}),
        ({"size_bytes": len(TEXT.encode()) + 1}, {}),
    ],
)
def test_nonidentical_or_unproven_write_read_pairs_remain_verbatim(freeze, write_changes, read_changes):
    raw = freeze(*_write(**write_changes), *_read(**read_changes))
    assert project_repeated_text(raw) is raw


def test_incomplete_failed_and_ambiguous_groups_cannot_supply_or_consume_references(freeze):
    unrelated = _tool_group("another_function", "other", {}, {}, status="failed")
    first = _read("one")
    failed = [ChatMessage(role="assistant", tool_calls=[*first[0].tool_calls, *unrelated[0].tool_calls]),
              first[1], unrelated[1]]
    for prior, history in [
        ((), [*_write()[:1], *first]),
        ((), [*_write(), *failed]),
        ((), [*failed, *_read("two")]),
        ((), [*_write("collision"), *_read("collision")]),
        (_write(), first),
        (_write("one"), [*_write(), *first]),
    ]:
        raw = freeze(*history, prior=prior)
        assert project_repeated_text(raw) is raw


def test_parallel_successes_do_not_use_same_batch_as_a_source(freeze):
    write, read = _write(), _read("one")
    group = ChatMessage(role="assistant", tool_calls=[*write[0].tool_calls, *read[0].tool_calls])
    raw = freeze(group, write[1], read[1], *_read("two"))
    projected = project_repeated_text(raw).continuation_messages
    assert projected[2] == read[1]
    assert _receipt(projected[4])["output"]["content_same_as"]["tool_call_id"] == "write"
