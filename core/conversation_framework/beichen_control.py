"""Beichen's correlated, private adapter to the normal conversation owner."""

from __future__ import annotations

from contextlib import contextmanager
from typing import Literal

from pydantic import Field, ValidationError

from core.shared.workbench_control_wire import BEICHEN_CONTROL_CURRENT, workbench_conversation_link
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    InteractiveError, TURN_OPERATIONS, TurnRequest, check_text,
)
from core.yichen_llm_workbench.v2.conversations.agents import AgentConflict, AgentDenied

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
_TURNS = {
    "send": "llm.interactive.turn.start", "queue": "llm.interactive.turn.queue",
    "steer": "llm.interactive.turn.steer", "resume_queue": "llm.interactive.queue.start",
    "stop": "llm.interactive.turn.interrupt", "draft_send": "llm.interactive.turn.start",
}
_RECEIPT_FIELDS = ("request_id", "turn_id", "turn_epoch", "action", "disposition", "entry_id", "revision")
_PAGE_TEXT_BYTES = 14400
_MESSAGE_TEXT_BYTES = 8192
_PRE_EFFECT_DENIALS = frozenset({
    "llm.interactive.input_invalid", "llm.interactive.model_denied", "llm.interactive.model_unavailable",
    "llm.interactive.queue_conflict", "llm.interactive.queue_entry_missing", "llm.interactive.queue_full",
    "llm.interactive.scope_denied", "llm.interactive.turn_busy", "llm.interactive.turn_stale",
    "llm.interactive.turn_compacting", "llm.interactive.request_conflict", "llm.interactive.request_invalid",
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


def _project_receipt(receipt):
    return {key: receipt[key] for key in _RECEIPT_FIELDS if key in receipt}


def workbench_project_row(project):
    return {"project_id": project.project_id, "title": project.title, "parent_project_id": project.parent_project_id,
            "kind": "conversation" if project.logical else "project_plugin" if project.project_plugin else "project"}


def workbench_target_row(project, session):
    return {**workbench_project_row(project), "project_title": project.title, "title": session.title,
            "workspace_id": project.workspace_id, "conversation_id": session.conversation_id,
            "owner_epoch": session.owner_epoch, "agent_uid": session.agent_uid, "revision": session.revision,
            "state": session.state, "link": workbench_conversation_link(project.workspace_id, session.project_id,
                session.conversation_id, session.agent_uid)}


def workbench_history(host, target):
    page = host.read_events(target.project_id, target.conversation_id, after_sequence=target.after_sequence,
                            limit=target.limit)
    messages = []
    used = 0
    for event in page["events"]:
        kind, payload = event["kind"], event["payload"]
        if kind == "item.completed":
            role = {"user_message": "user", "assistant_message": "assistant"}.get(payload.get("item_type"))
            item_id = payload.get("item_id")
        elif kind == "message":
            role = payload.get("role")
            item_id = payload.get("item_id", payload.get("message_id"))
        else:
            continue
        if role not in {"user", "assistant"} or not isinstance(payload.get("text"), str):
            continue
        raw_text = payload["text"].encode("utf-8")
        # Model results are excerpts, never an unbounded provider or history dump.
        message = {"sequence": event["sequence"], "role": role,
                   "text": raw_text[:_MESSAGE_TEXT_BYTES].decode("utf-8", "ignore"),
                   "text_truncated": len(raw_text) > _MESSAGE_TEXT_BYTES, "message_id": item_id,
                   "turn_id": payload.get("turn_id"), "turn_epoch": payload.get("turn_epoch"),
                   "part_index": payload.get("part_index", 0), "complete": payload.get("complete", True)}
        if payload.get("channel") in {"commentary", "final_answer"}:
            message["channel"] = payload["channel"]
        size = len(canonical(message))
        if messages and used + size > _PAGE_TEXT_BYTES:
            return {"messages": messages, "next_sequence": event["sequence"] - 1,
                    "has_more": True, "tail_incomplete": page["tail_incomplete"]}
        if size > _PAGE_TEXT_BYTES:
            # JSON escape expansion is at most six bytes per input byte.
            message.update(text=raw_text[:2048].decode("utf-8", "ignore"), text_truncated=True)
            size = len(canonical(message))
        messages.append(message)
        used += size
    return {"messages": messages, "next_sequence": page["next_sequence"], "has_more": page["has_more"],
            "tail_incomplete": page["tail_incomplete"]}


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
    queue = host._history.queue_snapshot(session.conversation_id, preview=False)
    terminal = None if agent.last_turn_id is None else host._history.latest_terminal_turn(
        session.conversation_id, agent.last_turn_id, reply_bytes=2048)
    return {"target": workbench_target_row(project, session),
            "active_turn": None if active is None else dict(zip(("turn_id", "turn_epoch", "state"), active)),
            "terminal": None if terminal is None else {"turn_id": agent.last_turn_id, "turn_epoch": terminal.turn_epoch,
                "state": terminal.state, "reply_excerpt": terminal.reply_excerpt},
            "queue": {"revision": queue["revision"], "paused": queue["paused"],
                      "entry_ids": [item["entry_id"] for item in queue["entries"]]},
            "outcome_unknown": terminal is not None and terminal.state == "unknown"}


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
            if (command.action not in CONVERSATION_ACTIONS and command.action not in TIMER_MODELS
                    or (value.delete_approval is not None and command.action != "delete")):
                return {"status": "rejected", "code": "conversation.framework.beichen_control_request_invalid"}
            with self._invocation(value, fresh) as (actor, delegated):
                if command.action in TIMER_MODELS:
                    result = host._schedule_control.model_control(command.action, command.arguments,
                        actor=actor, delegation=delegated,
                        fresh=lambda: host._request_actor() is actor and fresh(), operation_id=command.operation_id)
                else:
                    arguments = CONVERSATION_ACTIONS[command.action].model_validate(command.arguments)
                    result = self._conversation(actor, delegated, command, arguments, fresh, select_runtime,
                        local_owner=value.local_owner_access, delete_approved=value.delete_approval is not None)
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
                or (local_owner and project.owner_id != actor.subject_id)
                or (not local_owner and ("read" not in grants or right not in grants))):
            raise FrameworkError("session_denied")
        return project, session

    @staticmethod
    def _operation(delegated, operation_id):
        return digest(["beichen.workbench.control.v1", delegated, operation_id])[:32]

    def _conversation(self, actor, delegated, command, arguments, fresh, select_runtime, *, local_owner, delete_approved):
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
            right = ("manage" if action == "delete" else "read" if action in {
                "receipt", "status", "history", "agents", "presentation_receipt", "draft_read"} else "send")
            project, session = self._target(actor, delegated, arguments, right, local_owner=local_owner)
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
        if action == "delete":
            host._finish_deletion(work)
            return {"deleted": {"project_id": project.project_id, "conversation_id": session.conversation_id}}
        if action == "receipt":
            receipt_operation = ("llm.interactive.queue.receipt" if arguments.action in {"queue", "resume_queue"}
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
                expected = {"send": "start", "draft_send": "start", "queue": "queue",
                            "resume_queue": "queue.start", "stop": "interrupt", "steer": "steer"}[arguments.action]
                if receipt is not None and receipt.get("action") != expected:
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
        if isinstance(arguments, (Send, Steer)):
            check_text(arguments.text)
        host = self._host
        operation = _TURNS[action]
        request = TURN_OPERATIONS[operation].model_validate({**arguments.model_dump(exclude={"owner_epoch"}),
            "request_id": request_id})
        runtime = select_runtime(activate=True)
        if runtime is None:
            raise InteractiveError("llm.interactive.model_unavailable")
        # The Run/request fence is not a lease for already-accepted work. Its
        # ordinary binding follows the same live ACL after the callback exits.
        # Update just the transient command fence after the original admission.
        # Automatic queue progression still uses the freshly bound session ACL.
        in_dispatch = True
        with host._guard:
            self._target(actor, delegated, arguments, "send", local_owner=local_owner)
            binding = host.issue_binding(arguments.project_id, arguments.conversation_id,
                _control_subject=None if local_owner else delegated,
                _control_current=lambda: not in_dispatch or fresh())
        try:
            if not fresh() or binding.owner_epoch != arguments.owner_epoch:
                raise FrameworkError("beichen_control_denied")
            receipt = runtime.dispatch_interactive(binding=binding, operation=operation, request=request)
        finally:
            in_dispatch = False
        if type(receipt) is not dict or receipt.get("request_id") != request_id:
            raise FrameworkError("beichen_control_result_unknown")
        return receipt
