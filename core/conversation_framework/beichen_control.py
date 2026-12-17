"""Beichen's correlated, private adapter to the normal conversation owner."""

from __future__ import annotations

from contextlib import contextmanager
from typing import Literal

from pydantic import Field, ValidationError, model_validator

from core.shared.workbench_control_wire import BEICHEN_CONTROL_CURRENT, workbench_conversation_link
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    InteractiveError, TURN_OPERATIONS, TurnRequest, check_text,
)
from core.yichen_llm_workbench.v2.agent_runtime.ledger import USAGE_FIELDS
from core.yichen_llm_workbench.v2.conversations.agents import AgentConflict, AgentDenied
from core.yichen_llm_workbench.v2.conversations.history import HistoryError

from .contracts import FrameworkError
from .schedule_control import MODEL_SCHEDULE_DENIALS, TIMER_MODELS
from .storage import STORAGE_FAILURES, canonical, digest
from .wire import ObjectId, SessionCreate, SessionDelete, StrictModel


_MAX_SAFE_INTEGER = 2**53 - 1


class Page(StrictModel):
    after: ObjectId | None = None
    limit: int = Field(default=12, ge=1, le=24)


class Targets(Page):
    project_id: ObjectId | None = None
    agent_uid: ObjectId | None = None


class Projects(Page):
    all_projects: bool = False


class Create(StrictModel):
    title: str = Field(min_length=1, max_length=128)
    project_id: ObjectId | None = None


class Target(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=_MAX_SAFE_INTEGER)


class History(Target):
    after_sequence: int = Field(default=0, ge=0, le=_MAX_SAFE_INTEGER)
    limit: int = Field(default=16, ge=1, le=24)


class Agents(Target, Page):
    pass


class Delete(Target):
    expected_revision: int = Field(ge=1, le=_MAX_SAFE_INTEGER)


class DraftRead(Target):
    include_text: bool = False
    offset: int = Field(default=0, ge=0, le=_MAX_SAFE_INTEGER)
    limit: int = Field(default=512, ge=1, le=2048)


class DraftRevision(Target):
    expected_revision: int = Field(ge=0, le=_MAX_SAFE_INTEGER)


class DraftEdit(DraftRevision):
    text: str = Field(min_length=1, max_length=24 * 1024)


class DraftPatch(DraftRevision):
    find: str = Field(min_length=1, max_length=24 * 1024)
    replace: str = Field(max_length=24 * 1024)


class Send(Target):
    text: str = Field(min_length=1, max_length=24 * 1024)


class Stop(Target):
    expected_turn_id: ObjectId
    expected_turn_epoch: ObjectId


class Steer(Stop):
    text: str = Field(min_length=1, max_length=24 * 1024)


class ResumeQueue(Target):
    expected_revision: int = Field(ge=0, le=2**53 - 1)
    entry_id: ObjectId | None = None


class Receipt(Target):
    operation_id: ObjectId
    action: Literal["send", "queue", "steer", "resume_queue", "stop", "draft_send"]


class SidebarShow(Target):
    view: Literal["info", "timeline", "files", "browser"]


class SidebarPreview(Target):
    attachment_id: ObjectId


class PresentationReceipt(Target):
    operation_id: ObjectId


PRESENTATION_ACTIONS = {
    "sidebar_show": SidebarShow, "sidebar_hide": Target, "sidebar_preview": SidebarPreview,
    "presentation_receipt": PresentationReceipt,
}

CONVERSATION_ACTIONS = {
    "targets": Targets, "projects": Projects, "create": Create, "status": Target, "send": Send,
    "history": History, "agents": Agents, "delete": Delete,
    "queue": Send, "steer": Steer, "resume_queue": ResumeQueue, "stop": Stop,
    "receipt": Receipt, "draft_read": DraftRead, "draft_edit": DraftEdit,
    "draft_patch": DraftPatch, "draft_clear": DraftRevision, "draft_send": DraftRevision, **PRESENTATION_ACTIONS,
}


class Cards(Target):
    after: ObjectId | None = None
    limit: int = Field(default=4, ge=1, le=8)


class Decision(Target):
    card_id: ObjectId
    decision: Literal["approve", "deny"]
    reason: str | None = Field(default=None, min_length=1, max_length=480)

    @model_validator(mode="after")
    def validate_reason(self):
        if "reason" in self.model_fields_set and not (self.reason or "").strip():
            raise ValueError("omit an empty reason")
        return self


class Answer(Target):
    card_id: ObjectId
    option_id: Literal["a", "b", "c"] | None = None
    text: str | None = Field(default=None, min_length=1, max_length=24 * 1024)

    @model_validator(mode="after")
    def exact_reply(self):
        fields = self.model_fields_set & {"option_id", "text"}
        if len(fields) != 1 or not (self.option_id or (self.text or "").strip()):
            raise ValueError("select one option or supply one answer")
        return self


class Progress(Target):
    after_sequence: int | None = Field(default=None, ge=0, le=_MAX_SAFE_INTEGER)
    before_sequence: int | None = Field(default=None, ge=1, le=_MAX_SAFE_INTEGER)
    limit: int = Field(default=16, ge=1, le=24)

    @model_validator(mode="after")
    def page_direction(self):
        if self.after_sequence is not None and self.before_sequence is not None:
            raise ValueError("specify only one direction")
        return self


class BeichenSend(Send):
    text: str = Field(max_length=24 * 1024)
    attachment_ids: list[ObjectId] = Field(default_factory=list, max_length=4)


class QueueEntry(DraftRevision):
    entry_id: ObjectId


class QueueUpdate(QueueEntry):
    text: str = Field(min_length=1, max_length=24 * 1024)


class QueueReorder(DraftRevision):
    entry_ids: list[ObjectId] = Field(min_length=1, max_length=100)

    @model_validator(mode="after")
    def unique_entries(self):
        if len(set(self.entry_ids)) != len(self.entry_ids):
            raise ValueError("duplicate queue entry")
        return self


class BeichenResumeQueue(ResumeQueue):
    expected_turn_id: ObjectId | None = None
    expected_turn_epoch: ObjectId | None = None


class BeichenReceipt(Target):
    operation_id: ObjectId
    action: Literal["send", "queue", "steer", "resume_queue", "stop", "draft_send", "answer", "decide",
                    "queue_update", "queue_remove", "queue_reorder"]
    before_sequence: int | None = Field(default=None, ge=1, le=_MAX_SAFE_INTEGER)

    @model_validator(mode="after")
    def paged_decision_only(self):
        if self.action != "decide" and self.before_sequence is not None:
            raise ValueError("only decisions use a cursor")
        return self


# Keep the Workbench model's runtime validator as narrow as its tool schema.
_BEICHEN_ACTIONS = {
    **CONVERSATION_ACTIONS, "send": BeichenSend, "queue": BeichenSend, "receipt": BeichenReceipt,
    "resume_queue": BeichenResumeQueue, "cards": Cards, "decide": Decision, "answer": Answer,
    "progress": Progress, "queue_list": Agents, "queue_update": QueueUpdate, "queue_remove": QueueEntry,
    "queue_reorder": QueueReorder,
}
_OWNER_ACTIONS = _BEICHEN_ACTIONS.keys() - CONVERSATION_ACTIONS.keys()
_QUEUE_RECEIPTS = {"queue", "resume_queue", "queue_update", "queue_remove", "queue_reorder"}
_TURNS = {
    "send": "llm.interactive.turn.start", "queue": "llm.interactive.turn.queue",
    "steer": "llm.interactive.turn.steer", "resume_queue": "llm.interactive.queue.start",
    "stop": "llm.interactive.turn.interrupt", "draft_send": "llm.interactive.turn.start",
    "answer": "llm.interactive.turn.start", "queue_update": "llm.interactive.queue.update",
    "queue_remove": "llm.interactive.queue.remove", "queue_reorder": "llm.interactive.queue.reorder",
}
_RECEIPT_FIELDS = ("request_id", "turn_id", "turn_epoch", "action", "disposition", "entry_id", "revision")
_PAGE_TEXT_BYTES = 14400
_MESSAGE_TEXT_BYTES = 8192
_PRE_EFFECT_DENIALS = frozenset({
    "llm.interactive.input_invalid", "llm.interactive.model_denied", "llm.interactive.model_unavailable",
    "llm.interactive.queue_conflict", "llm.interactive.queue_entry_missing", "llm.interactive.queue_full",
    "llm.interactive.scope_denied", "llm.interactive.turn_busy", "llm.interactive.turn_stale",
    "llm.interactive.turn_compacting", "llm.interactive.request_conflict", "llm.interactive.request_invalid",
    "llm.interactive.question_stale", "llm.interactive.queue_steer_has_attachments",
    "llm.interactive.queue_steer_policy_changed", "llm.interactive.queue_steer_incompatible",
    "llm.interactive.queue_entry_interrupted", "conversation.framework.beichen_control_request_invalid",
    "conversation.framework.approval_expired", "conversation.framework.approval_invalidated",
    "conversation.framework.approval_stopped", "conversation.framework.approval_denied",
    "conversation.framework.actor_denied", "conversation.framework.session_denied",
    "conversation.framework.beichen_control_denied", "conversation.framework.mutation_conflict",
    "conversation.framework.project_denied", "conversation.framework.revision_conflict",
    "conversation.framework.session_busy", "conversation.framework.cursor_invalid",
    "conversation.framework.read_cancelled", "conversation.framework.agent_view_unavailable",
    "conversation.framework.native_identity_changed", "conversation.framework.native_identity_invalid",
    "conversation.framework.beichen_control_core_approval_required",
    "conversation.framework.presentation_unavailable", "conversation.framework.presentation_busy",
    "conversation.framework.presentation_conflict", "conversation.framework.presentation_request_invalid",
    "conversation.framework.attachment_unavailable",
    "conversation.framework.draft_revision_conflict", "conversation.framework.draft_empty",
    "conversation.framework.draft_invalid", "conversation.framework.draft_patch_conflict",
})


class _Command(StrictModel):
    action: str = Field(min_length=1, max_length=32)
    operation_id: ObjectId
    arguments: dict


class _Request(StrictModel):
    owner_person_id: str = Field(min_length=1, max_length=256)
    subject_id: str = Field(min_length=1, max_length=256)
    workspace_id: str = Field(min_length=1, max_length=256)
    identity_epoch: str = Field(min_length=1, max_length=256)
    beichen_session: str = Field(min_length=1, max_length=120)
    command: _Command
    # Only the native parent transport sets these, never a capability argument.
    local_owner_access: bool = False
    delete_approval: Literal["beichen_core", "human_core"] | None = None
    card_write_access: bool = False
    card_approval: Literal["beichen_core"] | None = None


def _project_receipt(receipt):
    projected = {key: receipt[key] for key in _RECEIPT_FIELDS if key in receipt}
    if "question_reply" in receipt:
        projected["card_id"] = receipt["question_reply"]["question_id"]
    return projected


def workbench_project_row(project):
    return {"project_id": project.project_id, "title": project.title, "parent_project_id": project.parent_project_id,
            "kind": "conversation" if project.logical else "project_plugin" if project.project_plugin else "project"}


def workbench_target_row(project, session):
    return {**workbench_project_row(project), "project_title": project.title, "title": session.title,
            "workspace_id": project.workspace_id, "conversation_id": session.conversation_id,
            "owner_epoch": session.owner_epoch, "agent_uid": session.agent_uid, "revision": session.revision,
            "state": session.state, "link": workbench_conversation_link(project.workspace_id, session.project_id,
                session.conversation_id, session.agent_uid)}


def workbench_history(host, target, *, include_attachment_index=False, recent_page=None):
    page = (host.read_events(target.project_id, target.conversation_id, after_sequence=target.after_sequence,
                             limit=target.limit) if recent_page is None else recent_page)
    messages = []
    used = 0
    events = page["events"]
    previous = events[0]["sequence"] if recent_page is not None and events and events[0]["sequence"] > 1 else None
    for event in events if recent_page is None else reversed(events):
        kind, payload = event["kind"], event["payload"]
        if kind == "item.completed":
            role = {"user_message": "user", "assistant_message": "assistant"}.get(payload.get("item_type"))
            item_id = payload.get("item_id")
        elif kind == "message":
            role = payload.get("role")
            item_id = payload.get("item_id", payload.get("message_id"))
        else:
            continue
        if role not in {"user", "assistant"}:
            continue
        attachments = []
        if include_attachment_index:
            from .local_history import history_message_attachments
            attachments = history_message_attachments(host, target, payload, sequence=event["sequence"])
        if not isinstance(payload.get("text"), str) and not attachments:
            continue
        raw_text = payload["text"].encode("utf-8") if isinstance(payload.get("text"), str) else b""
        # Model results are excerpts, never an unbounded provider or history dump.
        message = {"sequence": event["sequence"], "role": role,
                   "text": raw_text[:_MESSAGE_TEXT_BYTES].decode("utf-8", "ignore"),
                   "text_truncated": len(raw_text) > _MESSAGE_TEXT_BYTES, "message_id": item_id,
                   "turn_id": payload.get("turn_id"), "turn_epoch": payload.get("turn_epoch"),
                   "part_index": payload.get("part_index", 0), "complete": payload.get("complete", True)}
        if payload.get("channel") in {"commentary", "final_answer"}:
            message["channel"] = payload["channel"]
        if attachments:
            message["attachments"] = attachments[:8]
            if len(attachments) > 8:
                message["next_attachment_offset"] = 8
        size = len(canonical(message))
        if messages and (used + size > _PAGE_TEXT_BYTES or len(messages) >= target.limit):
            if recent_page is not None:
                previous = event["sequence"] + 1
                break
            return {"messages": messages, "next_sequence": event["sequence"] - 1,
                    "has_more": True, "tail_incomplete": page["tail_incomplete"]}
        if size > _PAGE_TEXT_BYTES:
            # JSON escape expansion is at most six bytes per input byte.
            message.update(text=raw_text[:2048].decode("utf-8", "ignore"), text_truncated=True)
            size = len(canonical(message))
        messages.append(message)
        used += size
    if recent_page is not None:
        messages.reverse()
    return {"messages": messages, "next_sequence": page["next_sequence"], "has_more": page["has_more"],
            "tail_incomplete": page["tail_incomplete"],
            **({"previous_before_sequence": previous} if recent_page is not None else {})}


def workbench_agents(host, target):
    with host._guard:
        page = host.agent_view(target.project_id, target.conversation_id, cursor=target.after, limit=target.limit)
        next_after = page["next_cursor"] if len(page["children"]) == target.limit else None
        # The standard relation page includes other live conversations. Neither
        # their rows nor a cursor pointing only to those rows is exposed here.
        if next_after is not None:
            try:
                following = host._agent_page(host._actor(), target.project_id, target.conversation_id,
                                             cursor=next_after, limit=1, issue_cursor=False)
            except (AgentConflict, AgentDenied) as error:
                raise FrameworkError("agent_view_unavailable") from error
            if not following.children:
                next_after = None
        return {"agent": page["self"], "children": page["children"], "next_after": next_after}


def workbench_status(host, project, session):
    host._recover_history(session)
    if session.conversation_id in host._unknown_history:
        raise FrameworkError("history_result_unknown")
    agent = host._agents.owner_record(session.agent_uid)
    if agent is None:
        raise FrameworkError("agent_source_unavailable")
    unsettled = host._history.unresolved_turns(session.conversation_id)
    active = next(((uid, epoch, state) for uid, epoch, state in unsettled if uid == agent.turn_id), None)
    queue = host._history.queue_snapshot(session.conversation_id, preview=True)
    terminal = None if agent.last_turn_id is None else host._history.latest_terminal_turn(
        session.conversation_id, agent.last_turn_id, reply_bytes=2048)
    return {"target": workbench_target_row(project, session),
            "active_turn": None if active is None else dict(zip(("turn_id", "turn_epoch", "state"), active)),
            "terminal": None if terminal is None else {"turn_id": agent.last_turn_id, "turn_epoch": terminal.turn_epoch,
                "state": terminal.state, "reply_excerpt": terminal.reply_excerpt},
            "queue": {"revision": queue["revision"], "paused": queue["paused"],
                      "entry_ids": [item["entry_id"] for item in queue["entries"]]},
            "outcome_unknown": terminal is not None and terminal.state == "unknown"}


def _page(rows, request, key, field):
    start = 0
    if request.after is not None:
        start = next((i + 1 for i, row in enumerate(rows) if row[key] == request.after), None)
        if start is None:
            raise FrameworkError("cursor_invalid")
    page = []
    used = 0
    for row in rows[start:start + request.limit]:
        size = len(canonical(row))
        if size > _PAGE_TEXT_BYTES and field == "cards":
            # Do not present an abridged decision as if the complete operation was visible.
            row = {**row, "preview": None, "preview_too_large": True, "can_decide": False}
            size = len(canonical(row))
        if page and used + size > _PAGE_TEXT_BYTES:
            break
        used += size
        page.append(row)
    more = start + len(page) < len(rows)
    return {field: page, "next_after": page[-1][key] if more else None}


def _event_page(host, session, *, limit, after=None, before=None):
    host._recover_history(session)
    if session.conversation_id in host._unknown_history:
        raise FrameworkError("history_result_unknown")
    try:
        if after is not None:
            return host._history.read(session.conversation_id, after_sequence=after, limit=limit)
        return host._history.read_window(session.conversation_id, limit=limit,
                                         through_sequence=None if before is None else before - 1)
    except HistoryError as error:
        if str(error) == "conversation.cursor_ahead":
            raise FrameworkError("cursor_invalid") from error
        raise


def _decision_receipt(host, session, operation_id, before):
    # Read the first recorded settlement, not a later consumption or expiry.
    page = _event_page(host, session, limit=24, before=before)
    for event in page.events:
        payload = event["payload"]
        if (event["kind"] == "approval.resolved" and payload.get("decision_source") == "beichen"
                and payload.get("_beichen_operation_id") == operation_id
                and payload.get("status") in {"approved", "denied"}):
            return {"receipt": {"card_id": payload["approval_id"], "status": payload["status"],
                                "turn_id": payload["turn_id"], "turn_epoch": payload["turn_epoch"],
                                "decision_source": "beichen"}}
    previous = page.events[0]["sequence"] if page.events and page.events[0]["sequence"] > 1 else None
    return {"receipt": None, "previous_before_sequence": previous, "tail_incomplete": page.tail_incomplete}


def _progress(host, actor, project, session, request):
    from .local_history import history_message_attachments

    recent = request.after_sequence is None
    page = _event_page(host, session, limit=request.limit, after=request.after_sequence, before=request.before_sequence)
    events = host._read_event_projection(actor, project, session, page, preview=True)
    attachments = hasattr(host, "attachments") and host._feature(actor, "attachment.read")
    fields = ("turn_id", "turn_epoch", "state", "status", "reason_code", "diagnostic_code", "code",
              "item_type", "channel", "descriptor_ref", "approval_id", "decision_source", "answer_source",
              "action", "disposition", "revision", "paused", "request_id", "entry_id")
    rows, used = [], 0
    for event in reversed(events) if recent else events:
        payload, kind = event["payload"], event["kind"]
        row = {"sequence": event["sequence"], "kind": kind}
        row.update({key: payload[key] for key in fields if key in payload and type(payload[key]) in (str, int, bool)})
        if kind == "model.usage":
            row.update(usage_kind=payload["kind"], **{key: payload.get(key) for key in USAGE_FIELDS})
        if kind == "turn.command" and "question_reply" in payload:
            row["question_id"] = payload["question_reply"]["question_id"]
        if attachments and (kind == "message" or kind == "item.completed"
                            and payload.get("item_type") in {"assistant_message", "user_message"}):
            index = history_message_attachments(host, request, payload, sequence=event["sequence"])
            if index:
                row["attachments"] = index[:8]
                if len(index) > 8:
                    row["more_attachments"] = True
        size = len(canonical(row))
        if rows and used + size > _PAGE_TEXT_BYTES:
            break
        rows.append(row)
        used += size
    if recent:
        rows.reverse()
    return {"events": rows, "next_sequence": rows[-1]["sequence"] if rows else page.next_sequence,
            "has_more": page.has_more or (not recent and len(rows) < len(events)),
            "tail_incomplete": page.tail_incomplete,
            "previous_before_sequence": rows[0]["sequence"] if rows and rows[0]["sequence"] > 1 else None}


class BeichenConversationControl:
    def __init__(self, host):
        self._host = host

    @contextmanager
    def _invocation(self, value, fresh):
        if not fresh():
            raise FrameworkError("beichen_control_denied")
        identity = (value.owner_person_id, value.subject_id, value.workspace_id, value.identity_epoch)
        delegated = "beichen-control:" + digest([*identity[:3], value.beichen_session])
        # Only the private authenticated callback can enter this invocation.
        # Regular renderer/native commands do not read or accept this principal.
        with self._host.invocation({"owner_person_id": identity[0], "subject_id": identity[1],
                "workspace_id": identity[2], "identity_epoch": identity[3],
                "operation": "conversation.framework.session.list", "payload": {}},
                _control_only=True):
            yield self._host._actor(), delegated

    def dispatch(self, payload, *, request_id, cancelled, select_runtime):
        host = self._host

        def fresh():
            return host._native_gateway is not None and not cancelled() and host._schedule_native_check(
                request_id, BEICHEN_CONTROL_CURRENT) and not cancelled()

        try:
            value = _Request.model_validate(payload)
            command = value.command
            if (command.action not in _BEICHEN_ACTIONS and command.action not in TIMER_MODELS
                    or (value.delete_approval is not None and command.action != "delete")
                    or ("card_write_access" in value.model_fields_set and command.action != "cards")
                    or ("card_approval" in value.model_fields_set and command.action not in {"cards", "decide"})
                    or (not value.local_owner_access and (value.card_write_access or value.card_approval))):
                return {"status": "rejected", "code": "conversation.framework.beichen_control_request_invalid"}
            with self._invocation(value, fresh) as (actor, delegated):
                if command.action in TIMER_MODELS:
                    result = host._schedule_control.model_control(command.action, command.arguments,
                        actor=actor, delegation=delegated,
                        fresh=lambda: host._request_actor() is actor and fresh(), operation_id=command.operation_id)
                else:
                    if not value.local_owner_access and command.action in _OWNER_ACTIONS:
                        raise FrameworkError("beichen_control_denied")
                    models = _BEICHEN_ACTIONS if value.local_owner_access else CONVERSATION_ACTIONS
                    arguments = models[command.action].model_validate(command.arguments)
                    result = self._conversation(actor, delegated, command, arguments, fresh, select_runtime,
                        local_owner=value.local_owner_access, delete_approved=value.delete_approval is not None,
                        card_write=value.card_write_access, card_core=value.card_approval == "beichen_core")
                if not fresh():
                    raise FrameworkError("beichen_control_result_unknown")
            return {"status": "observed", **result}
        except ValidationError:
            return {"status": "rejected", "code": "conversation.framework.beichen_control_request_invalid"}
        except InteractiveError as error:
            if error.code in _PRE_EFFECT_DENIALS | MODEL_SCHEDULE_DENIALS:
                return {"status": "rejected", "code": error.code}
            return {"status": "outcome_unknown", "code": "conversation.framework.beichen_control_result_unknown"}
        except (ValueError, *STORAGE_FAILURES):
            return {"status": "outcome_unknown", "code": "conversation.framework.beichen_control_result_unknown"}

    def _target(self, actor, delegated, target, right, *, local_owner):
        project, session = self._host._session(actor, target.project_id, target.conversation_id, right)
        grants = session.grants.get(delegated, ())
        if (session.owner_id != actor.subject_id or session.owner_epoch != target.owner_epoch
                or self._host.is_private_design(project.project_id, session.conversation_id)
                or (local_owner and project.owner_id != actor.subject_id)
                or (not local_owner and ("read" not in grants or right not in grants))):
            raise FrameworkError("session_denied")
        return project, session

    @staticmethod
    def _operation(delegated, operation_id):
        return digest(["beichen.workbench.control.v1", delegated, operation_id])[:32]

    def _conversation(self, actor, delegated, command, arguments, fresh, select_runtime, *, local_owner,
                      delete_approved, card_write, card_core):
        host, action = self._host, command.action
        control_subject = None if local_owner else delegated
        operation_id = self._operation(delegated, command.operation_id)
        with host._guard:
            host._open()
            if host._request_actor() is not actor or not fresh():
                raise FrameworkError("beichen_control_denied")
            if action == "targets":
                rows = []
                if arguments.agent_uid is not None:
                    root = host._agents.owner_root(arguments.agent_uid) if host._agents.owner_record(arguments.agent_uid) is not None else None
                    agent_uid = root.uid if root is not None else arguments.agent_uid
                else:
                    agent_uid = None
                for uid, session in sorted(host._catalog.state.sessions.items()):
                    if (uid <= (arguments.after or "") or (not local_owner and "read" not in session.grants.get(delegated, ()))
                            or (arguments.project_id is not None and session.project_id != arguments.project_id)
                            or (agent_uid is not None and session.agent_uid != agent_uid)
                            or session.owner_id != actor.subject_id or session.state != "open"):
                        continue
                    project = host._catalog.state.projects.get(session.project_id)
                    if (project is not None and not project.deleting and project.workspace_id == actor.workspace_id
                            and not host.is_private_design(project.project_id, session.conversation_id)
                            and (not local_owner or project.owner_id == actor.subject_id)):
                        rows.append(workbench_target_row(project, session))
                        if len(rows) > arguments.limit:
                            break
                rows, more = rows[:arguments.limit], len(rows) > arguments.limit
                return {"targets": rows, "next_after": rows[-1]["conversation_id"] if more else None}
            if action == "projects":
                if not local_owner:
                    raise FrameworkError("beichen_control_denied")
                rows = []
                for uid, project in sorted(host._catalog.state.projects.items()):
                    if (uid <= (arguments.after or "") or project.logical or project.deleting
                            or project.owner_id != actor.subject_id or project.workspace_id != actor.workspace_id):
                        continue
                    rows.append(workbench_project_row(project))
                    if len(rows) > arguments.limit:
                        break
                rows, more = rows[:arguments.limit], len(rows) > arguments.limit
                return {"projects": rows, "next_after": rows[-1]["project_id"] if more else None}
            if action == "create":
                if arguments.project_id is not None:
                    if not local_owner or host._project(actor, arguments.project_id, "create_session").owner_id != actor.subject_id:
                        raise FrameworkError("project_denied")
                request = SessionCreate(project_id=arguments.project_id, mutation_id=operation_id, title=arguments.title)
                key = host._mutation_key(actor, operation_id)
                fingerprint = digest(["beichen.workbench.session.create.v1", delegated, request.title,
                                      *([request.project_id] if request.project_id is not None else [])])
                prior = host._catalog.state.mutations.get(key)
                if prior is not None:
                    if prior.operation != "session.create" or prior.request_sha256 != fingerprint:
                        raise FrameworkError("mutation_conflict")
                    if prior.state != "done":
                        raise FrameworkError("mutation_result_unknown")
                    project, session = host._session(actor, prior.project_id, prior.conversation_id, "read")
                    if "read" not in session.grants.get(delegated, ()):
                        raise FrameworkError("session_denied")
                else:
                    host._mutate(actor, "session.create", request, key, fingerprint,
                                 session_grants={delegated: ["read", "send"]})
                    committed = host._catalog.state.mutations[key]
                    project, session = host._session(actor, committed.project_id, committed.conversation_id, "read")
                return {"target": workbench_target_row(project, session)}
            if action == "delete" and (not local_owner or not delete_approved):
                raise FrameworkError("beichen_control_core_approval_required")
            if not local_owner and (action.startswith("draft_") or (action == "receipt" and arguments.action == "draft_send")):
                # The legacy published read/send grant never included unpublished text.
                raise FrameworkError("beichen_control_denied")
            if action == "delete":
                request = SessionDelete(project_id=arguments.project_id, conversation_id=arguments.conversation_id,
                    expected_owner_epoch=arguments.owner_epoch, expected_revision=arguments.expected_revision,
                    mutation_id=operation_id)
                key = host._mutation_key(actor, operation_id)
                prior = host._catalog.state.mutations.get(key)
                fingerprint = host._mutation_request_sha("session.delete", request, prior)
                if prior is not None:
                    if prior.operation != "session.delete" or prior.request_sha256 != fingerprint:
                        raise FrameworkError("mutation_conflict")
                    if prior.state == "done":
                        return {"deleted": {"project_id": arguments.project_id, "conversation_id": arguments.conversation_id}}
                    # Only the native owner may reconcile an already accepted cleanup.
                    raise FrameworkError("deletion_result_unknown")
            right = ("manage" if action == "delete" else "approve" if action == "decide" else "read" if action in {
                "receipt", "status", "history", "agents", "presentation_receipt", "draft_read",
                "cards", "progress", "queue_list"} else "send")
            project, session = self._target(actor, delegated, arguments, right, local_owner=local_owner)
            if action == "cards":
                rows = host._beichen_cards(actor, project, session, core=card_core)
                return _page([{**row, "can_decide": card_write and row["can_decide"]} for row in rows],
                             arguments, "card_id", "cards")
            if action == "progress":
                return _progress(host, actor, project, session, arguments)
            if action == "receipt" and arguments.action == "decide":
                self._target(actor, delegated, arguments, "approve", local_owner=local_owner)
                return _decision_receipt(host, session, self._operation(delegated, arguments.operation_id),
                                         arguments.before_sequence)
            if action == "queue_list":
                host._recover_history(session)
                if session.conversation_id in host._unknown_history:
                    raise FrameworkError("history_result_unknown")
                queue = host._history.queue_snapshot(session.conversation_id, preview=True)
                return {"revision": queue["revision"], "paused": queue["paused"],
                        **_page(queue["entries"], arguments, "entry_id", "entries")}
            if action == "status":
                return workbench_status(host, project, session)
            if action == "history":
                return workbench_history(host, arguments)
            if action == "agents":
                return workbench_agents(host, arguments)
            if action == "delete":
                if not fresh():
                    raise FrameworkError("beichen_control_denied")
                work = host._mutate(actor, "session.delete", request, key, fingerprint)
            if action in PRESENTATION_ACTIONS:
                if action == "presentation_receipt":
                    exact = self._operation(delegated, arguments.operation_id)
                    return {"presentation": host.presentation.receipt(actor, session, operation_id=exact)}
                details = arguments.model_dump(exclude={"project_id", "conversation_id", "owner_epoch"})
                return {"operation_id": command.operation_id, "presentation": host.presentation.offer(
                    actor, session, action=action, operation_id=operation_id, arguments=details)}
            if action in {"draft_read", "draft_edit", "draft_patch", "draft_clear"}:
                return {"draft": host.control_drafts.apply(session, action, operation_id,
                    **arguments.model_dump(exclude={"project_id", "conversation_id", "owner_epoch"}))}
            if action == "draft_send":
                prepared = host.control_drafts.prepare_send(session, operation_id, arguments.expected_revision)
                if "receipt" in prepared:
                    return {"operation_id": command.operation_id, "receipt": _project_receipt(prepared["receipt"])}
        if action == "decide":
            decision = host._resolve_beichen_approval(actor, project, session,
                card_id=arguments.card_id, decision=arguments.decision, reason=arguments.reason,
                core=card_core, fresh=fresh, operation_id=operation_id)
            return {"operation_id": command.operation_id, "decision": decision}
        if action == "delete":
            host._finish_deletion(work)
            return {"deleted": {"project_id": project.project_id, "conversation_id": session.conversation_id}}
        if action == "receipt":
            receipt_operation = ("llm.interactive.queue.receipt" if arguments.action in _QUEUE_RECEIPTS
                                 else _TURNS[arguments.action])
            request = TurnRequest(project_id=arguments.project_id, conversation_id=arguments.conversation_id,
                                  request_id=self._operation(delegated, arguments.operation_id))
            with host._guard:
                _, session = self._target(actor, delegated, arguments, "read", local_owner=local_owner)
                if arguments.action == "draft_send":
                    self._target(actor, delegated, arguments, "send", local_owner=local_owner)
                    prepared = host.control_drafts.observe_send(session, request.request_id)
                    if prepared is None:
                        return {"receipt": None}
                    if "receipt" in prepared:
                        return {"receipt": _project_receipt(prepared["receipt"])}
                if receipt_operation == "llm.interactive.queue.receipt":
                    receipt = host.read_operation_receipt(receipt_operation, request)
                else:
                    binding = host.issue_binding(arguments.project_id, arguments.conversation_id,
                                                 _control_subject=control_subject)
                    receipt = binding.lookup_receipt(request.request_id)
                expected = {"send": "start", "draft_send": "start", "answer": "start", "queue": "queue",
                            "queue_update": "queue.update", "queue_remove": "queue.remove", "queue_reorder": "queue.reorder",
                            "resume_queue": "queue.start", "stop": "interrupt", "steer": "steer"}[arguments.action]
                if receipt is not None and (receipt.get("action") != expected
                        or ("question_reply" in receipt) != (arguments.action == "answer")):
                    receipt = None
                if receipt is not None and arguments.action == "draft_send":
                    host.control_drafts.finish_send(session, request.request_id, receipt=receipt)
            return {"receipt": None if receipt is None else _project_receipt(receipt)}

        if action == "draft_send":
            message = Send(project_id=arguments.project_id, conversation_id=arguments.conversation_id,
                           owner_epoch=arguments.owner_epoch, text=prepared["text"])
            try:
                receipt = self._turn(actor, delegated, action, message, fresh, select_runtime,
                                     local_owner=local_owner, request_id=prepared["request_id"])
            except InteractiveError as error:
                if error.code in _PRE_EFFECT_DENIALS:
                    with host._guard:
                        _, session = self._target(actor, delegated, arguments, "send", local_owner=local_owner)
                        host.control_drafts.finish_send(session, operation_id, not_executed=True)
                raise
            with host._guard:
                _, session = self._target(actor, delegated, arguments, "send", local_owner=local_owner)
                host.control_drafts.finish_send(session, operation_id, receipt=receipt)
        else:
            receipt = self._turn(actor, delegated, action, arguments, fresh, select_runtime,
                                 local_owner=local_owner, request_id=operation_id)
        return {"operation_id": command.operation_id, "receipt": _project_receipt(receipt)}

    def _turn(self, actor, delegated, action, arguments, fresh, select_runtime, *, local_owner, request_id):
        if isinstance(arguments, (Send, Steer, QueueUpdate)) and not (
                isinstance(arguments, BeichenSend) and arguments.attachment_ids and not arguments.text):
            check_text(arguments.text)
        host = self._host
        operation = _TURNS[action]
        fields = arguments.model_dump(exclude={"owner_epoch"}, exclude_unset=True)
        if local_owner and action in {"send", "queue", "answer", "draft_send"}:
            fields["question_ui"] = True
        # The Run/request fence is not a lease for already-accepted work. Its
        # ordinary binding follows the same live ACL after the callback exits.
        # Update just the transient command fence after the original admission.
        # Automatic queue progression still uses the freshly bound session ACL.
        in_dispatch = True
        with host._guard:
            project, session = self._target(actor, delegated, arguments, "send", local_owner=local_owner)
            binding = host.issue_binding(arguments.project_id, arguments.conversation_id,
                _control_subject=None if local_owner else delegated,
                _beichen_cards=local_owner,
                _control_current=lambda: not in_dispatch or fresh())
            if action == "answer":
                # A retry is checked against the original start digest, never a later question.
                prior = binding.lookup_receipt(request_id)
                if prior is not None:
                    card = prior.get("question_reply")
                    if not card or card.get("question_id") != arguments.card_id:
                        raise InteractiveError("llm.interactive.request_conflict")
                else:
                    card = next((row for row in host._beichen_cards(actor, project, session, core=False)
                                 if row["kind"] == "question" and row["card_id"] == arguments.card_id), None)
                    if card is None:
                        raise InteractiveError("llm.interactive.question_stale")
                reply = {"question_id": fields.pop("card_id"), "turn_id": card["turn_id"],
                         "turn_epoch": card["turn_epoch"]}
                if arguments.option_id is not None:
                    reply["option_id"] = fields.pop("option_id")
                    fields["text"] = ""
                fields["question_reply"] = reply
        request = TURN_OPERATIONS[operation].model_validate({**fields, "request_id": request_id})
        runtime = select_runtime(activate=True)
        if runtime is None:
            raise InteractiveError("llm.interactive.model_unavailable")
        try:
            if not fresh() or binding.owner_epoch != arguments.owner_epoch:
                raise FrameworkError("beichen_control_denied")
            receipt = runtime.dispatch_interactive(binding=binding, operation=operation, request=request)
        finally:
            in_dispatch = False
        if type(receipt) is not dict or receipt.get("request_id") != request_id:
            raise FrameworkError("beichen_control_result_unknown")
        return receipt
