"""Private projection of same-turn, anonymously read public web citations."""

from __future__ import annotations

from hashlib import sha256
import re
from typing import Annotated
from urllib.parse import unquote

from markdown_it import MarkdownIt
from pydantic import Field, StringConstraints

from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.context import _exchange
from core.yichen_llm_workbench.v2.agent_runtime.contracts import ObjectId, valid_object_id
from core.yichen_llm_workbench.v2.agent_runtime.timeline import valid_effect_timing
from core.yichen_llm_workbench.v2.artifacts import redact_source_uri
from core.yichen_llm_workbench.v2.task_runtime_web_body import WEB_BODY_OPEN_PROJECTION
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF
from core.yichen_llm_workbench.web_policy import WebPolicyError, normalize_public_url

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES, digest
from .wire import StrictModel


LIST_CITATIONS = "conversation.framework.citations.list"
PRIVATE_CITATIONS = "_local_public_citations"
_WEB_OPEN_NAME = tool_function_name(WEB_OPEN_DESCRIPTOR_REF)
_SHA256 = re.compile(r"[a-f0-9]{64}")
_SOURCE_REF = re.compile(r"web-source:[a-f0-9]{64}")
_MARKER = re.compile(r"\[\[cite:(web-source:[a-f0-9]{64})\]\]")
# Restrict paths that could be normalized differently by a browser or contain
# credentials encoded as path parameters. Ordinary percent-encoded text is OK.
_URL_PATH = re.compile(r"(?:[a-zA-Z0-9/._~!$&'()*+,\-]|%[a-fA-F0-9]{2})*")
_CREDENTIAL_SEGMENT = re.compile(r"(?:api[-_]?key|auth(?:orization)?|(?:access[-_]?)?token|secret|password|signature)", re.I)
_MAX_SOURCES = 16
_MAX_TEXT_BYTES = 256 * 1024
_MAX_URL_BYTES = 2048
_MAX_EXCHANGES = 192
_MAX_RESPONSE_BYTES = 192 * 1024
_READ_PAGES = 8
_PAGE_EVENTS = 80


class _Anchor(StrictModel):
    turn_id: ObjectId
    turn_epoch: ObjectId
    item_id: ObjectId
    terminal_event_id: ObjectId
    text_sha256: Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]


class _ListRequest(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    anchors: Annotated[list[_Anchor], Field(min_length=1, max_length=96)]


def _marker_rule(state, silent):
    match = _MARKER.match(state.src, state.pos, state.posMax)
    if match is None:
        return False
    if not silent:
        state.push("local_public_citation", "", 0).content = match.group(1)
    state.pos = match.end()
    return True


_MARKDOWN = MarkdownIt("commonmark")
_MARKDOWN.inline.ruler.after("link", "local_public_citation", _marker_rule)


def _source_markers(text):
    if "[[cite:" not in text:
        return ()
    refs = {}
    for block in _MARKDOWN.parse(text):
        links = 0
        for inline in block.children or ():
            if inline.type == "link_open":
                links += 1
            elif inline.type == "link_close":
                links -= 1
            elif inline.type == "local_public_citation" and not links:
                refs.setdefault(inline.content, None)
                if len(refs) == _MAX_SOURCES:
                    return tuple(refs)
    return tuple(refs)


def _public_target(url, source_ref, final_origin):
    if (type(url) is not str or not 1 <= len(url) <= _MAX_URL_BYTES or not url.isascii()
            or any(not 33 <= ord(char) <= 126 or char in "?\\#" for char in url)):
        return None
    try:
        normalized, scheme, _, port, path = normalize_public_url(url)
        if scheme != "https" or port != 443 or not _URL_PATH.fullmatch(path):
            return None
        # Reject escaped path separators, dot segments and URL syntax that
        # can acquire a different meaning on the actual click navigation.
        for raw in path.split("/"):
            segment = unquote(raw, errors="strict")
            if (segment in {".", ".."} or _CREDENTIAL_SEGMENT.fullmatch(segment)
                    or any(ord(c) < 33 or ord(c) == 127 or c in "/\\?#@;=%" for c in segment)):
                return None
        if (source_ref != "web-source:" + sha256(normalized.encode("utf-8")).hexdigest()
                or final_origin != redact_source_uri(normalized).redacted_uri):
            return None
        return normalized
    except (ValueError, WebPolicyError):
        return None


def _open_evidence(event, turn, authority, refs):
    payload = event["payload"]
    if (event["kind"] != "rollout.exchange" or _turn(payload) != turn
            or payload.get("authority_revision") != authority):
        return None
    try:
        exchange = _exchange(payload["messages"])
    except (KeyError, ValueError, TypeError, RecursionError):
        return None
    args, output = exchange["arguments"], exchange["result"]
    if (exchange["tool"] != _WEB_OPEN_NAME or args.keys() != {"url"} or type(output) is not dict
            or output.get("surface") != "model" or output.get("status") != "succeeded"
            or output.get("disposition") != "executed_no_effect" or output.get("executed") is not True
            or output.get("effect") is not False or output.get("outcome_known") is not True
            or output.get("error") is not None or "truncated" in output
            or type(output.get("result_ref")) is not str
            or not re.fullmatch(r"current-web-result:[a-f0-9]{64}", output["result_ref"])):
        return None
    body = output.get("result")
    if (type(body) is not dict or body.get("kind") != WEB_BODY_OPEN_PROJECTION
            or body.get("disposition") != "succeeded" or body.get("direct_read_baseline") is not True
            or body.get("failure_code") is not None or body.get("failure_stage") is not None
            or body.get("parser_input_truncated") is not False):
        return None
    source_ref, content_sha, excerpt = (body.get(key) for key in ("source_identity_ref", "content_sha256", "body_excerpt"))
    if (type(source_ref) is not str or source_ref not in refs or not _SOURCE_REF.fullmatch(source_ref)
            or type(content_sha) is not str or not _SHA256.fullmatch(content_sha)
            or type(excerpt) is not str or not excerpt.strip()
            or type(body.get("body_offset_characters")) is not int or body["body_offset_characters"] != 0
            or type(body.get("body_end_characters")) is not int or body["body_end_characters"] != len(excerpt)
            or type(body.get("body_available_characters")) is not int or body["body_available_characters"] < len(excerpt)):
        return None
    target = _public_target(args["url"], source_ref, body.get("final_url"))
    return None if target is None else (source_ref, target, content_sha)


def _turn(payload):
    return payload.get("turn_id"), payload.get("turn_epoch")


def _turn_events(history, conversation, turn):
    through = None
    for _ in range(_READ_PAGES):
        page = history.read_window(conversation, limit=_PAGE_EVENTS, through_sequence=through)
        if page.tail_incomplete or not page.events:
            return
        for event in reversed(page.events):
            if _turn(event["payload"]) == turn:
                yield event
        through = page.events[0]["sequence"] - 1
        if not through:
            return


def _final_text(events, item_id):
    parts = []
    expected, size = None, 0
    for event in events:
        row = event["payload"]
        if event["kind"] == "rollout.exchange" or _turn_started(event):
            break
        if event["kind"] != "item.completed" or row.get("item_id") != item_id:
            continue
        part, text = row.get("part_index"), row.get("text")
        if (row.get("item_type") != "assistant_message" or row.get("channel") not in (None, "final_answer")
                or type(part) is not int or part < 0 or type(text) is not str
                or row.get("complete") is not (expected is None)
                or (expected is not None and part != expected)):
            break
        size += len(text.encode("utf-8"))
        if size > _MAX_TEXT_BYTES:
            break
        parts.append(text)
        if part == 0:
            return "".join(reversed(parts))
        expected = part - 1
    return None


def _turn_started(event):
    row = event["payload"]
    return ((event["kind"] == "turn.state" and row.get("state") == "queued")
            or (event["kind"] == "turn.command" and row.get("action") in {"start", "queue"}
                and row.get("disposition") in {"queued", "accepted"}))


def _observed_tool(event, call_id):
    row = event["payload"]
    timing = row.get("timing")
    if event["kind"] != "effect.state" or row.get("state") != "observed" or not timing:
        return False
    if not valid_effect_timing(event["event_id"], row, {}):
        return False
    fact, = timing
    return (fact["kind"] == "tool" and fact.get("tool_effect_id") == call_id
            and fact["state"] == "completed" and fact.get("outcome") == "succeeded")


def _closed_sources(events, turn, authority, refs):
    observed, ambiguous = {}, set()
    candidate, call_id, completed = None, None, False
    for event in events:
        kind, row = event["kind"], event["payload"]
        if _turn_started(event) or kind == "rollout.compacted":
            return {ref: observed[ref][1] for ref in refs if ref in observed and ref not in ambiguous}
        if kind == "rollout.exchange":
            proof = _open_evidence(event, turn, authority, refs)
            candidate = None if proof is None else (proof, event["event_id"])
            call_id, completed = None, False
        elif candidate is not None and kind != "turn.command":
            if call_id is None and (kind == "item.completed" and row.get("item_type") == "tool_result"
                    and row.get("descriptor_ref") == WEB_OPEN_DESCRIPTOR_REF and row.get("status") == "completed"
                    and valid_object_id(row.get("call_id"))):
                call_id = row["call_id"]
            elif call_id is not None and not completed and (kind == "tool.state"
                    and row.get("descriptor_ref") == WEB_OPEN_DESCRIPTOR_REF and row.get("state") == "completed"
                    and row.get("effect_id") == call_id == row.get("call_id")):
                completed = True
            else:
                if completed and _observed_tool(event, call_id):
                    (ref, _, content_sha), exchange_id = candidate
                    prior = observed.setdefault(ref, (content_sha, exchange_id))
                    if prior[0] != content_sha:
                        ambiguous.add(ref)
                candidate = None
    return {}  # A clipped journal range must not stand in for the full proof.


class ConversationCitations:
    def __init__(self, host):
        self.host = host

    def _scope(self, actor, project, session):
        host = self.host
        agent = host._agents.owner_record(session.agent_uid)
        if (actor is None or not actor.core_admin
                or (actor.subject_id, actor.workspace_id) != (session.owner_id, project.workspace_id)
                or project.owner_id != actor.subject_id or agent is None or agent.manager_uid is not None
                or (agent.owner_epoch, agent.project_id, agent.subject_id) != (
                    session.owner_epoch, project.project_id, session.owner_id)
                or session.conversation_id in host._unknown_history
                or not host._project_allowed(actor, project, "read")
                or WEB_OPEN_DESCRIPTOR_REF not in host._visible_refs(actor, tool=True)):
            return None
        selection = host._approval_selection(actor, session)
        if (selection.mode == "custom" and host._workspace_permission_policy(actor.workspace_id)
                .custom_rules.get(WEB_OPEN_DESCRIPTOR_REF) == "deny"):
            return None
        with host._native_lock:
            identity = host._native_identity if host._native_actor is actor else None
        if identity is None:
            return None
        authority = host._permission_stamp(actor, project, session, selection)
        # The live native envelope fences login epochs. Durable history belongs
        # to the same person, principal and workspace after a normal cold start.
        scope = digest(["conversation.public-citations.v1", *identity[:3], project.project_id,
                        session.conversation_id, session.agent_uid, session.owner_epoch, authority])
        return authority, scope

    def final_record(self, context, payload):
        host = self.host
        turn, item_id = _turn(payload), payload.get("final_item_id")
        if (payload.get("state") != "completed" or payload.get("code") or "workbench_question" in payload
                or not all(valid_object_id(value) for value in (*turn, item_id))
                or WEB_OPEN_DESCRIPTOR_REF not in context.tool_refs
                or not host._local_host_command_context(context)):
            return None
        try:
            project, session = host._bound_scope(context, "read")
            current = self._scope(context.actor, project, session)
            if current is None or current[0] != context.permission_revision:
                return None
            authority, scope = current
            events = _turn_events(host._history, context.history_id, turn)
            text = _final_text(events, item_id)
            if text is None or not (refs := _source_markers(text)):
                return None
            sources = _closed_sources(events, turn, authority, refs)
            if sources:
                return {"scope": scope, "text_sha256": sha256(text.encode("utf-8")).hexdigest(),
                        "sources": sources}
        except (FrameworkError, ValueError, RecursionError, *STORAGE_FAILURES):
            # Optional proof must never turn a completed answer into unknown.
            pass
        return None

    def read(self, payload):
        request = _ListRequest.model_validate(payload)
        host = self.host
        actor = host._request_actor()
        if actor is None:
            raise FrameworkError("native_operation_denied")
        with host._guard:
            host._open()
            project, session = host._session(actor, request.project_id, request.conversation_id, "read")
            try:
                current = self._scope(actor, project, session)
                if current is None:
                    return {"citations": []}
                authority, scope = current
                terminal_ids = tuple(dict.fromkeys(a.terminal_event_id for a in request.anchors))
                terminal_events = {row["event_id"]: row for row in host._history.events_by_id(
                    request.conversation_id, terminal_ids)}
                candidates = []
                exchange_ids = {}
                for index, anchor in enumerate(request.anchors):
                    event = terminal_events.get(anchor.terminal_event_id)
                    if event is None or event["kind"] != "turn.state":
                        continue
                    row, turn = event["payload"], (anchor.turn_id, anchor.turn_epoch)
                    record = row.get(PRIVATE_CITATIONS)
                    if (_turn(row) != turn or row.get("state") != "completed" or row.get("code")
                            or row.get("final_item_id") != anchor.item_id or type(record) is not dict
                            or record.get("scope") != scope or record.get("text_sha256") != anchor.text_sha256):
                        continue
                    sources = record.get("sources")
                    if type(sources) is not dict or not 1 <= len(sources) <= _MAX_SOURCES:
                        continue
                    for ref, uid in sources.items():
                        if (type(ref) is str and _SOURCE_REF.fullmatch(ref) and valid_object_id(uid)
                                and (uid in exchange_ids or len(exchange_ids) < _MAX_EXCHANGES)):
                            exchange_ids[uid] = None
                            candidates.append((index, turn, event["sequence"], ref, uid))
                if not candidates:
                    return {"citations": []}
                exchanges = {row["event_id"]: row for row in host._history.events_by_id(
                    request.conversation_id, tuple(exchange_ids))}
                citations, used = [], 0
                for index, turn, sequence, ref, uid in candidates:
                    event = exchanges.get(uid)
                    if event is None or event["sequence"] >= sequence:
                        continue
                    proof = _open_evidence(event, turn, authority, {ref})
                    if proof is None:
                        continue
                    _, url, _ = proof
                    used += len(url) + len(ref) + 64
                    if used > _MAX_RESPONSE_BYTES:
                        break
                    citations.append({"anchor": index, "source_ref": ref, "url": url})
                if host._request_actor() is actor and self._scope(actor, project, session) == current:
                    return {"citations": citations}
            except (FrameworkError, *STORAGE_FAILURES):
                pass
        return {"citations": []}
