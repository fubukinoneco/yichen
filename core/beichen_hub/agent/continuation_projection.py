"""Model-only references to the exact text of settled engineering reads."""

from __future__ import annotations

import json
from collections import Counter
from hashlib import sha256

from core.llm_core import ChatMessage, ToolCall

from ..contracts import FrozenPromptContext, ToolExecutionStatus


_READ = "engineering_fs_read_text"
_WRITE = "engineering_fs_write_text"
_MIN_TEXT_CHARACTERS = 2048
_READ_FIELDS = {"path", "content", "start_line", "end_line", "next_start_line",
                "outcome", "limit_reached", "size_bytes"}
_WRITE_FIELDS = {"path", "created", "size_bytes"}


def _success_output(message: ChatMessage) -> dict | None:
    if len(message.content) != 1 or message.content[0].type != "text":
        return None
    try:
        receipt = json.loads(message.content[0].text or "")
    except (TypeError, ValueError, RecursionError):
        return None
    if (
        not isinstance(receipt, dict)
        or receipt.keys() != {"status", "output"}
        or receipt["status"] != ToolExecutionStatus.SUCCEEDED.value
        or not isinstance(receipt["output"], dict)
    ):
        return None
    return receipt["output"]


def _exact_path(call: ToolCall, output: dict) -> str | None:
    path = output.get("path")
    # Don't equate a leased absolute path, an alias, or another managed root.
    if (
        not isinstance(path, str)
        or path != call.arguments.get("path")
        or any(character in path for character in ("\\", ":", "\0"))
        or any(part in {"", ".", ".."} for part in path.split("/"))
    ):
        return None
    return path


def _whole_text_bytes(text: object, output: dict) -> bytes | None:
    if not isinstance(text, str) or len(text) < _MIN_TEXT_CHARACTERS:
        return None
    try:
        encoded = text.encode("utf-8")
    except UnicodeError:
        return None
    size = output.get("size_bytes")
    return encoded if type(size) is int and size == len(encoded) else None


def project_repeated_text(frozen: FrozenPromptContext) -> FrozenPromptContext:
    """Project only from source groups retained in this exact request candidate."""
    if frozen.formal_input_only or frozen.auxiliary_attention:
        return frozen
    original = frozen.continuation_messages
    if not any(call.name == _READ for message in original for call in message.tool_calls):
        return frozen
    history = [*frozen.prior_messages, *original]
    calls_seen = Counter(call.call_id for message in history for call in message.tool_calls)
    results_seen = Counter(message.tool_call_id for message in history if message.role == "tool")
    writes: dict[str, tuple[str, str]] = {}
    reads: dict[tuple[str, int], tuple[str, dict]] = {}
    projected = None
    for index, assistant in enumerate(original):
        calls = assistant.tool_calls
        if not any(call.name in {_READ, _WRITE} for call in calls):
            continue
        results = original[index + 1:index + 1 + len(calls)]
        if len(results) != len(calls) or any(
            result.role != "tool"
            or result.tool_call_id != call.call_id
            or calls_seen[call.call_id] != 1
            or results_seen[call.call_id] != 1
            for call, result in zip(calls, results, strict=True)
        ):
            continue
        outputs = [_success_output(result) for result in results]
        if any(output is None for output in outputs):
            continue
        # A reference must point to an earlier settled group, never a peer
        # result of the same batch or an already abbreviated record.
        new_writes: dict[str, tuple[str, str]] = {}
        new_reads: dict[tuple[str, int], tuple[str, dict]] = {}
        for offset, (call, output, message) in enumerate(zip(calls, outputs, results, strict=True), index + 1):
            if output is None or call.name not in {_READ, _WRITE}:
                continue
            path = _exact_path(call, output)
            if path is None:
                continue
            if call.name == _WRITE:
                text = call.arguments.get("content")
                if (
                    output.keys() == _WRITE_FIELDS
                    and type(output["created"]) is bool
                    and isinstance(text, str)
                    and _whole_text_bytes(text, output) is not None
                ):
                    new_writes[path] = (call.call_id, text)
                continue
            start_line = call.arguments.get("start_line", 1)
            max_lines = call.arguments.get("max_lines", 500)
            if (
                output.keys() != _READ_FIELDS
                or type(start_line) is not int or start_line != 1
                or type(max_lines) is not int or not 1 <= max_lines <= 10_000
                or type(output["start_line"]) is not int or output["start_line"] != start_line
                or type(output["end_line"]) is not int or not 1 <= output["end_line"] <= max_lines
                or output["outcome"] != "complete"
                or output["next_start_line"] is not None
                or output["limit_reached"] is not False
            ):
                continue
            text = output["content"]
            encoded = _whole_text_bytes(text, output)
            if encoded is None:
                continue
            write = writes.get(path)
            read = reads.get((path, max_lines))
            if write is not None and text == write[1]:
                source_id, field = write[0], "arguments.content"
            elif read is not None and output == read[1]:
                source_id, field = read[0], "output.content"
            else:
                new_reads.setdefault((path, max_lines), (call.call_id, output))
                continue
            short = {key: value for key, value in output.items() if key != "content"}
            short["content_same_as"] = {
                "tool_call_id": source_id,
                "field": field,
                "sha256": sha256(encoded).hexdigest(),
                "note": "This read returned exactly the text in the referenced field; use that text directly.",
            }
            wire = json.dumps(
                {"status": ToolExecutionStatus.SUCCEEDED.value, "output": short},
                ensure_ascii=True, sort_keys=True, separators=(",", ":"),
            )
            if len(wire) >= len(encoded):
                new_reads.setdefault((path, max_lines), (call.call_id, output))
                continue
            if projected is None:
                projected = list(original)
            part = message.content[0].model_copy(update={"text": wire})
            projected[offset] = message.model_copy(update={"content": [part]})
        writes.update(new_writes)
        reads.update(new_reads)

    if projected is None:
        return frozen
    return frozen.model_copy(update={"continuation_messages": projected, "source_fingerprint": None})
