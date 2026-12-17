"""Portable project chat text. Nothing in an archive can submit a turn or grant access."""
import json
from uuid import uuid4

from core.openai_wire import ASSISTANT_MESSAGE_PHASES
from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import HistoryError, MAX_PAGE_EVENTS

from .contracts import FrameworkError
from .project_archive_codec import require
from .session_branch import _Text, _confirmed_items, _MESSAGE_TYPES, _TERMINAL_STATES
from .storage import ProjectRecord, SessionRecord, STORAGE_FAILURES, canonical

_FORMAT = "yichen.project-chat-text.v1"
_BYTES = 8 * 1024 * 1024
_ROWS = 8192
_PART_CHARS = 16384
_MAX_SEED_EVENTS = 2 * _ROWS + _BYTES // _PART_CHARS
_SESSIONS = 256
_CHILDREN = 64
_FINAL_FIELDS = {"turn_id", "turn_epoch", "state", "final_item_id"}
_FINAL_LIST_FIELDS = _FINAL_FIELDS | {"final_item_ids"}
_PART_FIELDS = {"turn_id", "turn_epoch", "item_id", "item_type", "text", "part_index", "complete"}
_PART_CHANNEL_FIELDS = _PART_FIELDS | {"channel"}


def _uid():
    return uuid4().hex


def _title(value):
    require(type(value) is str and 1 <= len(value) <= 128 and value == value.strip() and "\0" not in value)


def _parse(data):
    require(type(data) is bytes and 0 < len(data) <= _BYTES)
    try:
        value = json.loads(data)
        require(type(value) is dict and value.keys() == {"format", "children", "sessions"}
                and value["format"] == _FORMAT and canonical(value) == data)
        children, sessions = value["children"], value["sessions"]
        require(type(children) is list and len(children) <= _CHILDREN
                and type(sessions) is list and len(sessions) <= _SESSIONS)
        for child in children:
            _title(child)
        count = 0
        for session in sessions:
            require(type(session) is dict and session.keys() == {"project", "title", "messages"}
                    and type(session["project"]) is int and 0 <= session["project"] <= len(children))
            _title(session["title"])
            rows = session["messages"]
            require(type(rows) is list)
            count += len(rows)
            require(count <= _ROWS)
            confirmed = {}
            for row in rows:
                require(type(row) is dict and row.keys() == {"role", "channel", "text", "turn", "confirmed"}
                        and row["role"] in ("user", "assistant") and type(row["turn"]) is int
                        and 0 <= row["turn"] < len(rows) and type(row["text"]) is str and row["text"]
                        and row["channel"] in (None, *ASSISTANT_MESSAGE_PHASES) and type(row["confirmed"]) is bool
                        and (row["role"] == "assistant" or row["channel"] is None))
                if row["confirmed"]:
                    require(row["role"] == "assistant" and row["channel"] in (None, "final_answer") and row["text"].strip())
                    confirmed[row["turn"]] = confirmed.get(row["turn"], 0) + 1
                    require(confirmed[row["turn"]] <= 128)
        return value
    except (ValueError, RecursionError) as error:
        raise FrameworkError("project_plugin_archive_invalid") from error


def validate(data):
    _parse(data)


def _events(history, cid):
    cursor = 0
    while True:
        page = history.read(cid, after_sequence=cursor)
        require(not page.tail_incomplete and page.next_sequence <= 50000)
        yield from page.events
        if not page.has_more:
            break
        require(page.next_sequence > cursor)
        cursor = page.next_sequence


def _messages(history, cid, budget):
    rows, confirmations = {}, {}
    for event in _events(history, cid):
        budget["events"] -= 1
        require(budget["events"] >= 0)
        p, kind = event["payload"], event["kind"]
        turn = (p.get("turn_id"), p.get("turn_epoch"))
        if not all(valid_object_id(v) for v in turn):
            continue
        if kind == "turn.state" and p.get("state") in _TERMINAL_STATES:
            confirmations[turn] = _confirmed_items(p, turn, p.get("final_item_id"), rows)
            continue
        typed = kind in ("item.started", "item.completed")
        if typed:
            role, item = _MESSAGE_TYPES.get(p.get("item_type")), p.get("item_id")
        elif kind == "message":
            role, item = p.get("role"), p.get("item_id", p.get("message_id"))
        else:
            continue
        if role not in ("user", "assistant") or not valid_object_id(item):
            continue
        key = (*turn, item)
        channel = p.get("channel")
        row = rows.get(key)
        if row is not None and row.typed and not typed:
            continue
        if row is None or (typed and not row.typed):
            row = rows[key] = _Text(role, channel, typed)
            budget["rows"] -= 1
            require(budget["rows"] >= 0)
        if kind == "item.started" or type(p.get("text")) is not str:
            continue
        require(row.role == role and (not row.parts or row.channel == channel) and not row.complete_at
                and p.get("part_index", 0) == len(row.parts))
        row.channel = channel
        row.parts.append(p["text"])
        budget["bytes"] -= len(p["text"].encode("utf-8"))
        require(budget["bytes"] >= 0)
        if p.get("complete", True) is True:
            row.complete_at = event["sequence"]
    mapped, result = {}, []
    for (turn, epoch, item), row in rows.items():
        if not row.complete_at or not any(row.parts) or row.channel not in (None, *ASSISTANT_MESSAGE_PHASES):
            continue
        key = (turn, epoch)
        result.append({"role": row.role, "text": "".join(row.parts), "turn": mapped.setdefault(key, len(mapped)),
                       "channel": row.channel if row.role == "assistant" else None,
                       "confirmed": item in confirmations.get(key, ())})
    return result


def capture(host, actor, project):
    require(host._actor() == actor and actor.core_admin and actor.subject_id == project.owner_id
            and not project.logical and project.parent_project_id is None
            and host._project(actor, project.project_id, "read") == project)
    state = host._catalog.state
    ordered = lambda row: (row.created_at_unix_ms, getattr(row, "conversation_id", None) or row.project_id)
    children = sorted((p for p in state.projects.values() if p.parent_project_id == project.project_id
                       and p.owner_id == actor.subject_id and not p.deleting), key=ordered)
    require(len(children) <= _CHILDREN)
    slots = {project.project_id: 0}
    for index, child in enumerate(children, 1):
        host._project(actor, child.project_id, "read")
        slots[child.project_id] = index
    sessions = []
    budget = {"events": 100000, "rows": _ROWS, "bytes": _BYTES}
    for s in sorted((s for s in state.sessions.values() if s.project_id in slots and s.state == "open"
                     and s.owner_id == actor.subject_id), key=ordered):
        require(len(sessions) < _SESSIONS)
        host._session(actor, s.project_id, s.conversation_id, "read")
        root = host._agents.owner_record(s.agent_uid)
        require(root is not None and root.manager_uid is None and root.project_id == s.project_id
                and root.subject_id == actor.subject_id and root.owner_epoch == s.owner_epoch)
        sessions.append({"project": slots[s.project_id], "title": s.title,
                         "messages": _messages(host._history, s.conversation_id, budget)})
    data = canonical({"format": _FORMAT, "children": [p.title for p in children], "sessions": sessions})
    validate(data)
    return data


def inspect(host, actor, project):
    try:
        data = capture(host, actor, project)
        value = json.loads(data)
        return len(data) if value["children"] or value["sessions"] else None
    except (FrameworkError, ValueError, *STORAGE_FAILURES):
        return None


def _seed(rows):
    turns, finals, events = {}, {}, []
    for row in rows:
        turn = row["turn"]
        if turn not in turns:
            turns[turn] = {"turn_id": _uid(), "turn_epoch": _uid()}
        scope, item, text = turns[turn], _uid(), row["text"]
        for start in range(0, len(text), _PART_CHARS):
            payload = {**scope, "item_id": item, "item_type": row["role"] + "_message",
                       "text": text[start:start + _PART_CHARS], "part_index": start // _PART_CHARS,
                       "complete": start + _PART_CHARS >= len(text)}
            if row["channel"] is not None:
                payload["channel"] = row["channel"]
            events.append((_uid(), "item.completed", payload))
        if row["confirmed"]:
            finals.setdefault(turn, []).append(item)
    for turn, items in finals.items():
        final = {**turns[turn], "state": "completed", "final_item_id": items[-1]}
        if len(items) > 1:
            final["final_item_ids"] = items
        events.append((_uid(), "turn.state", final))
    return tuple(events)


def _seed_prefix(history, cid, page):
    start, cursor = page.events[0]["sequence"] - 1, 0
    while cursor < start:
        before = history.read(cid, after_sequence=cursor, limit=min(MAX_PAGE_EVENTS, start - cursor))
        if not before.events or before.tail_incomplete:
            raise HistoryError("conversation.history_changed")
        yield from before.events
        cursor = before.next_sequence
    yield from page.events
    while page.has_more:
        page = history.read(cid, after_sequence=page.next_sequence)
        if not page.events or page.tail_incomplete:
            raise HistoryError("conversation.history_changed")
        yield from page.events


def _legacy_singleton(event):
    p = event["payload"]
    return (event["kind"] == "turn.state" and p.keys() == _FINAL_LIST_FIELDS and p["state"] == "completed"
            and valid_object_id(p["final_item_id"]) and type(p["final_item_ids"]) is list
            and p["final_item_ids"] == [p["final_item_id"]])


def preview_legacy_singletons(events):
    # A bounded cold preview cannot verify the full import seed or attest to its final items.
    return tuple({**event, "kind": "history.legacy_preview", "payload": {}}
                 if _legacy_singleton(event) else event for event in events)


def project_legacy_singletons(history, cid, page):
    """Project the old redundant singleton only after verifying the bounded text seed."""
    candidates = {event["sequence"] for event in page.events if _legacy_singleton(event)}
    if not candidates or page.tail_incomplete or max(candidates) > _MAX_SEED_EVENTS:
        return page.events

    # Import wrote all text parts before its terminal records. Follow that initial band
    # across pages, stopping at live traffic; a second claim for a turn is not a seed.
    cutoff = max(candidates)
    rows, owners, closed = {}, {}, set()
    used = 0
    for event in _seed_prefix(history, cid, page):
        seq, kind, p = event["sequence"], event["kind"], event["payload"]
        turn = (p.get("turn_id"), p.get("turn_epoch"))
        terminal = (kind == "turn.state" and p.keys() in (_FINAL_FIELDS, _FINAL_LIST_FIELDS)
                    and p["state"] == "completed")
        if seq > cutoff and not terminal:
            break
        if seq > _MAX_SEED_EVENTS or not all(valid_object_id(uid) for uid in turn):
            return page.events
        if terminal:
            if (turn in closed or not _confirmed_items(p, turn, p["final_item_id"], rows)
                    or (not closed and any(not row.complete_at for row in rows.values()))):
                return page.events
            closed.add(turn)
            continue
        if (closed or kind != "item.completed" or p.keys() not in (_PART_FIELDS, _PART_CHANNEL_FIELDS)
                or p["item_type"] not in ("user_message", "assistant_message") or not valid_object_id(p["item_id"])):
            return page.events
        item, text, channel = p["item_id"], p["text"], p.get("channel")
        role = _MESSAGE_TYPES[p["item_type"]]
        if (channel not in (None, *ASSISTANT_MESSAGE_PHASES) or (role == "user" and channel is not None)
                or type(text) is not str or not 0 < len(text) <= _PART_CHARS
                or type(p["complete"]) is not bool or (not p["complete"] and len(text) != _PART_CHARS)
                or owners.setdefault(item, turn) != turn or len(owners) > _ROWS):
            return page.events
        key = (*turn, item)
        row = rows.get(key)
        if row is None:
            row = rows[key] = _Text(role, channel, True)
        if (row.complete_at or row.role != role or row.channel != channel
                or type(p["part_index"]) is not int or p["part_index"] != len(row.parts)):
            return page.events
        try:
            used += len(text.encode("utf-8"))
        except UnicodeError:
            return page.events
        if used > _BYTES:
            return page.events
        row.parts.append(text)
        if p["complete"]:
            row.complete_at = seq

    return tuple({**event, "payload": {key: value for key, value in event["payload"].items() if key != "final_item_ids"}}
                 if event["sequence"] in candidates else event for event in page.events)


def restore(host, actor, project, data, current):
    value = _parse(data)
    current()
    require(host._actor() == actor and actor.core_admin and project.owner_id == actor.subject_id
            and project.workspace_id == actor.workspace_id and project.project_id not in host._catalog.state.projects)
    if value["sessions"]:
        require(host._feature(actor, "session.create") and host._feature(actor, "session.read")
                and host._permission_mode_allowed(actor, "user_approval"))
    if value["children"]:
        require(host._feature(actor, "project.create"))
    children, sessions = {}, {}
    slots = [project.project_id]
    for i, title in enumerate(value["children"], 1):
        pid, now = _uid(), project.created_at_unix_ms + i
        child = ProjectRecord(project_id=pid, parent_project_id=project.project_id, title=title,
                              owner_id=actor.subject_id, workspace_id=actor.workspace_id,
                              created_at_unix_ms=now, updated_at_unix_ms=now)
        slots.append(pid)
        children[pid] = child
    for i, source in enumerate(value["sessions"], 1):
        current()
        cid, now = _uid(), project.created_at_unix_ms + i
        require(cid not in host._catalog.state.sessions and cid not in sessions)
        host._history.create(cid)
        events = _seed(source["messages"])
        if events:
            host._history.ensure_seeded(cid, host._history.encode_seed(events))
        sessions[cid] = SessionRecord(conversation_id=cid, project_id=slots[source["project"]], agent_uid=_uid(),
            title=source["title"], owner_id=actor.subject_id, created_at_unix_ms=now, updated_at_unix_ms=now,
            permission_mode="user_approval", state="preparing")
    return children, sessions


def publish(host, actor, sessions, current):
    """Registration uses the normal owner check against the already-staged catalog."""
    result = {}
    for cid, s in sessions.items():
        current()
        require(host._actor() == actor and actor.core_admin and s.owner_id == actor.subject_id and s.state == "preparing"
                and host._catalog.state.sessions.get(cid) == s)
        host._project(actor, s.project_id, "create_session")
        for event in _events(host._history, cid):
            require(event["kind"] in ("item.completed", "turn.state"))
        root = host._agents.owner_record(s.agent_uid)
        if root is None:
            with host._agent_actor(actor) as acting:
                root = host._agents.register_root(actor=acting, uid=s.agent_uid, project_id=s.project_id)
        require(root.manager_uid is None and root.project_id == s.project_id and root.subject_id == actor.subject_id
                and root.owner_epoch == s.owner_epoch and root.turn_id is None)
        result[cid] = s.model_copy(update={"state": "open"})
    return result
