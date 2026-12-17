"""Bind native final prose to the public reads actually in its model request."""

from __future__ import annotations

import json
import re
from collections.abc import Sequence
from hashlib import sha256

from markdown_it import MarkdownIt

from core.llm_core import ChatMessage

from .contracts import HubResponseKind, HubRunStatus
from .contracts.common import response_id_for_emission
from .public_web import (
    PUBLIC_WEB_CITATION_MARKER, PUBLIC_WEB_SOURCE_REF, PUBLIC_WEB_TOOL, canonical_public_web_url,
    native_public_web_scope, public_web_receipt, public_web_source_ref,
)


MAX_NATIVE_CITATIONS = 16
MAX_CITATION_RECORD_BYTES = 36 * 1024
_MAX_TEXT_BYTES = 32768
_MAX_TOOL_MESSAGE_CHARS = 32768
_LEADING_BLANK_LINES = re.compile(r"^(?:[ \t]*\r?\n)+")
_MODEL_FINAL = re.compile(r"model:(inv_[a-f0-9]{32}):final")


def _marker_rule(state, silent):
    # The silent pass tests link-label structure. Let it count both brackets.
    if silent or state.linkLevel:
        return False
    match = PUBLIC_WEB_CITATION_MARKER.match(state.src, state.pos, state.posMax)
    if match is None:
        return False
    state.push("native_public_citation", "", 0).content = match[1]
    state.pos = match.end()
    return True


_MARKDOWN = MarkdownIt("commonmark")
_MARKDOWN.inline.ruler.after("link", "native_public_citation", _marker_rule)


def confirmed_native_text(text: object) -> str | None:
    if type(text) is not str or len(text) > _MAX_TEXT_BYTES:
        return None
    # Match MessageBlocks, not the trimmed history summary or the aggregate.
    text = _LEADING_BLANK_LINES.sub("", text)
    try:
        return text if text.strip() and len(text.encode("utf-8")) <= _MAX_TEXT_BYTES else None
    except UnicodeError:
        return None


def native_final_text_block(blocks: object) -> str | None:
    if type(blocks) is not list:
        return None
    for block in reversed(blocks):
        if type(block) is not dict:
            return None
        if block.get("kind") == "text":
            text = block.get("text")
            if type(text) is not str:
                return None
            if text.strip():
                return confirmed_native_text(text)
    return None


def native_text_sha256(text: str) -> str:
    return sha256(text.encode("utf-8")).hexdigest()


def citation_rows(value: object) -> list[dict[str, str]]:
    if type(value) is not list or len(value) > MAX_NATIVE_CITATIONS:
        return []
    refs = set()
    for row in value:
        if type(row) is not dict or row.keys() != {"source_ref", "url"}:
            return []
        ref, url = row["source_ref"], row["url"]
        if (type(ref) is not str or not PUBLIC_WEB_SOURCE_REF.fullmatch(ref) or ref in refs
                or type(url) is not str or canonical_public_web_url(url) != url or public_web_source_ref(url) != ref):
            return []
        refs.add(ref)
    return value


def _marked_sources(text: str) -> tuple[str, ...]:
    if "[[cite:" not in text:
        return ()
    refs = {}
    for block in _MARKDOWN.parse(text):
        if any(inline.type == "html_inline" for inline in block.children or ()):
            continue
        for inline in block.children or ():
            if inline.type == "native_public_citation":
                refs.setdefault(inline.content, None)
    return tuple(refs)


def _tool_replies(messages: Sequence[ChatMessage], refs: tuple[str, ...]) -> dict:
    """Only exact assistant-call/tool pairs retained after request compaction."""
    pending = {}
    replies, seen = {}, set()
    for message in messages:
        if message.role == "assistant":
            pending = {}
            for call in message.tool_calls or ():
                if call.call_id in seen:
                    replies.pop(call.call_id, None)
                    pending.pop(call.call_id, None)
                    continue
                seen.add(call.call_id)
                if call.name == PUBLIC_WEB_TOOL and call.arguments.keys() == {"url"}:
                    pending[call.call_id] = call.arguments
            continue
        if message.role != "tool":
            pending = {}
            continue
        call_id = message.tool_call_id
        arguments = pending.pop(call_id, None)
        if arguments is None:
            replies.pop(call_id, None)
            continue
        url = canonical_public_web_url(arguments["url"])
        if url is None or public_web_source_ref(url) not in refs or len(message.content) != 1:
            continue
        content = message.content[0]
        raw = content.text if content.type == "text" else None
        if not isinstance(raw, str) or len(raw) > _MAX_TOOL_MESSAGE_CHARS:
            continue
        try:
            payload = json.loads(raw)
        except (ValueError, RecursionError):
            continue
        if (type(payload) is not dict or payload.keys() != {"status", "output"} or payload["status"] != "succeeded"
                or public_web_receipt(payload["output"], canonical_url=url) is None):
            continue
        replies[call_id] = arguments, payload["output"]
    return replies


def prove_native_public_citations(application, delivery, *, request_id: str, expected_scope, final_text: str) -> list[dict[str, str]]:
    refs = _marked_sources(final_text)
    response = delivery.response
    emission = _MODEL_FINAL.fullmatch(delivery.emission_key)
    if (not refs or emission is None or response.kind != HubResponseKind.FINAL
            or response.response_id != response_id_for_emission(response.run_id, delivery.emission_key)):
        return []
    record = application.runtime_state.run_repository.get(response.run_id)
    root, trigger = record.root_event, record.trigger_event
    trusted = native_public_web_scope(root, trigger)
    if (trusted is None or trusted != expected_scope or record.managed_child_binding is not None
            or record.native_response_closed_reason is not None or response.inbound_event_id != trigger.event_id
            or response.reply_target != trigger.reply_target or trigger.source.external_event_id != request_id
            or record.state.status not in {HubRunStatus.RUNNING, HubRunStatus.COMPLETED}):
        return []
    invocation = emission[1]
    snapshot = application.runtime_evidence.prompt_snapshots.get_for_invocation(invocation)
    if (snapshot is None or snapshot.invocation_id != invocation or snapshot.run_id != response.run_id
            or snapshot.root_event_id != root.event_id or snapshot.trigger_event_id != trigger.event_id
            or snapshot.auxiliary_attention):
        return []
    replies = _tool_replies(snapshot.messages, refs)
    if not replies:
        return []
    journal = {}
    for request, result, receipt in application.runtime_state.tool_executions.delivered_public_web_results(response.run_id):
        call_id = request.provider_call_id
        journal[call_id] = (None if call_id in journal or receipt.delivered_at > response.created_at
                            else (request.arguments, result.output))
    sources = {output["source_identity_ref"]: output["url"]
               for call_id, (args, output) in replies.items() if journal.get(call_id) == (args, output)}
    # The terminal text is already byte-bounded. A stray marker must not take
    # a slot away from a source with a matching delivery receipt.
    return [{"source_ref": ref, "url": sources[ref]} for ref in refs if ref in sources][:MAX_NATIVE_CITATIONS]
