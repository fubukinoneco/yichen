"""Lossless references for repeated text in one visible Workbench request."""

import hashlib
import json
from collections import Counter
from functools import lru_cache

from .codec import tool_function_name
from .context import _EXCHANGE_PREFIX, _FALLBACK_RESULT, _exchange, _json, _public_context_message

_WRITES = {"create_file", "write_pages", "write_text"}


@lru_cache(maxsize=1)
def _actions():
    from core.conversation_framework.design_documents import DESIGN_REFS
    from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS

    return {
        **{tool_function_name(ref): action for ref, action in DESIGN_REFS.items()
           if action in ("create_file", "write_pages", "read_pages")},
        **{tool_function_name(ref): spec.action for ref, spec in ENGINEERING_TOOLS.items()
           if spec.action in ("write_text", "read_text")},
    }


def _reference(seen, key, text, location, call_id, *, reading, raw=None, digest=None):
    if raw is None:
        raw = text.encode("utf-8")
    if len(raw) < 1024:
        return None
    # Compare the text itself, not just a revision or a digest. Never rewrite a call.
    identity = key, text
    if reading and identity in seen:
        return seen[identity]
    if identity not in seen:
        seen[identity] = {"earlier": location, "sha256": digest or hashlib.sha256(raw).hexdigest(),
                          **({"call_id": call_id} if call_id else {})}
    return None


def _pages(seen, action, args, data, call_id):
    file = data["file"]
    uid, revision = file["file_id"], file["revision"]
    reading = action == "read_pages"
    start = 1 if action == "create_file" else args["start_page"]
    if (not isinstance(uid, str) or not uid or type(revision) is not int or revision < 1
            or type(start) is not int or start < 1
            or (action == "create_file" and revision != 1)
            or (action != "create_file" and (args["file_id"] != uid or type(args["expected_revision"]) is not int
                or revision != args["expected_revision"] + (0 if reading else 1)))
            or (reading and data["start_page"] != start)):
        return False
    pages = (data if reading else args)["pages"]
    if (type(pages) is not list or type(file["page_count"]) is not int or start + len(pages) - 1 > file["page_count"]
            or any(type(p) is not dict or type(p.get("title")) is not str or type(p.get("body")) is not str
                   or "body_same_as" in p for p in pages)):
        return False
    changed = False
    part = "result" if reading else "arguments"
    for index, page in enumerate(pages):
        key = ("page", uid, revision, start + index, page["title"])
        ref = _reference(seen, key, page["body"], f"{action}.{part}.pages[{index}].body", call_id, reading=reading)
        if ref:
            del page["body"]
            page["body_same_as"] = ref
            changed = True
    return changed


def _file(seen, action, args, data, call_id):
    reading = action == "read_text"
    if reading and (args.get("start_line", 1) != 1 or "offset" in args or "offset" in data
                    or data.get("start_line") != 1 or data["next_start_line"] is not None):
        return False
    text = (data if reading else args)["content"]
    paths = (args["path"], data["path"], data.get("relative_file", data["path"]))
    if (type(text) is not str or any(type(path) is not str or not path for path in paths)
            or "content_same_as" in data or len(raw := text.encode("utf-8")) != data["size_bytes"]
            or hashlib.sha256(raw).hexdigest() != data["sha256"]):
        return False
    location = "read_text.result.content" if reading else "write_text.arguments.content"
    ref = _reference(seen, ("file", paths, data["sha256"]), text, location, call_id,
                     reading=reading, raw=raw, digest=data["sha256"])
    if not ref:
        return False
    del data["content"]
    data["content_same_as"] = ref
    return True


def _project(seen, exchange, call_id):
    action = _actions().get(exchange["tool"])
    output = exchange["result"]
    if (not action or type(output) is not dict or output.get("executed") is not True
            or output.get("outcome_known") is not True or output.get("effect") is not (action in _WRITES)
            or output.get("error") or type(output.get("result")) is not dict):
        return False
    project = _file if action in ("read_text", "write_text") else _pages
    return project(seen, action, exchange["arguments"], output["result"], call_id)


def project_tool_replays(messages, snapshot, *, structured_tail=0):
    """Run after protocol restoration, for both capacity checks and actual sampling.

    Rollout projections are shallow copies. Only the very same content objects
    from current-authority exchanges count, never user text imitating their prefix.
    Rebuild the index after every compaction, so a lost source restores the first read.
    """
    settled = set()
    if snapshot is not None:
        settled = {id(entry.message.get("content")) for entry in snapshot.entries
                   if entry.ref.kind == "exchange" and entry.ref.authority_revision == snapshot.authority_revision}
    call_ids = Counter(item["tool_call_id"] for item in messages if type(item.get("tool_call_id")) is str)
    seen = {}
    projected = list(messages)
    for index, item in enumerate(messages):
        content = item.get("content")
        if type(content) is not str:
            continue
        try:
            if item.get("role") == "user" and id(content) in settled and content.startswith(_EXCHANGE_PREFIX):
                exchange = json.loads(content[len(_EXCHANGE_PREFIX):])
                if _project(seen, exchange, None):
                    projected[index] = {**item, "content": _EXCHANGE_PREFIX + _json(exchange)}
            elif index and ((item.get("role") == "tool" and call_ids[item.get("tool_call_id")] == 1) or (
                    index > len(messages) - structured_tail and item.get("role") == "user"
                    and content.startswith(_FALLBACK_RESULT))):
                previous = messages[index - 1]
                # A structured tool call has no assistant item metadata. Don't
                # reinterpret a quoted assistant reply and a subsequent user turn.
                native = item["role"] == "tool"
                exchange = _exchange((_public_context_message(previous) if native else previous, item))
                if _project(seen, exchange, item.get("tool_call_id")):
                    prefix = "" if native else _FALLBACK_RESULT
                    projected[index] = {**item, "content": prefix + _json(exchange["result"])}
        except (KeyError, ValueError, TypeError, RecursionError):
            # Unknown, incomplete or older provider shapes keep their original bytes.
            continue
    return projected
