"""Private desktop transcript windows, authorized by the conversation owner."""

from typing import Literal

from pydantic import Field, model_validator

from core.yichen_llm_workbench.v2.agent_runtime.contracts import CONTEXT_RECEIPT, QUEUE_RECEIPT
from core.yichen_llm_workbench.v2.conversations.history import HistoryError

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES
from .wire import ObjectId, StrictModel

READ_SESSION_HISTORY = "conversation.framework.session.history.read"
_MAX_SEQUENCE = 2**53 - 1


class SessionHistoryRequest(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=_MAX_SEQUENCE)
    mode: Literal["preview", "current", "before", "follow"]
    limit: int = Field(default=50, ge=1, le=100)
    sequence: int | None = Field(default=None, ge=0, le=_MAX_SEQUENCE)
    wait_ms: int = Field(default=0, ge=0, le=1000)
    after_live_revision: int | None = Field(default=None, ge=0, le=_MAX_SEQUENCE)
    receipt_ids: list[ObjectId] = Field(default_factory=list, max_length=3)

    @model_validator(mode="after")
    def check_mode(self):
        if (self.mode in {"before", "follow"}) != (self.sequence is not None):
            raise ValueError("wrong history cursor mode")
        if self.mode == "before" and self.sequence == 0:
            raise ValueError("history cursor has no predecessor")
        if self.mode != "follow" and (self.wait_ms or self.after_live_revision is not None):
            raise ValueError("only a forward read may wait")
        if self.mode in {"preview", "before"} and self.receipt_ids:
            raise ValueError("only an exact tail may prove receipt absence")
        if len(set(self.receipt_ids)) != len(self.receipt_ids):
            raise ValueError("duplicated history receipt request")
        return self


class SessionHistory:
    def __init__(self, host):
        self._host = host

    def require_current(self, actor, session, request):
        host = self._host
        if (session.owner_epoch != request.owner_epoch or host._actor() != actor
                or (host._resolve_bound_actor is not None
                    and host._resolve_bound_actor(actor.subject_id, actor.workspace_id) != actor)):
            raise FrameworkError("session_denied")

    def read(self, request, *, cancelled=None):
        host = self._host
        uid = request.conversation_id
        try:
            if request.mode == "follow":
                return host._read_events(request.project_id, uid, after_sequence=request.sequence, limit=request.limit,
                                         wait_ms=request.wait_ms, cancelled=cancelled,
                                         after_live_revision=request.after_live_revision, window=request)
            actor = host._actor()

            def scope():
                host._open()
                if cancelled is not None and cancelled.is_set():
                    raise FrameworkError("read_cancelled")
                project, session = host._session(actor, request.project_id, uid, "read")
                self.require_current(actor, session, request)
                return project, session

            with host._guard:
                project, session = scope()
                if request.mode == "preview":
                    page = host._history.preview_tail(uid, limit=request.limit)
                    return self._visual_page(host._read_event_projection(actor, project, session, page, preview=True), page)

            # The first preview already painted. A cold verification is required
            # for settled status, and must not hold the workspace authority lock.
            host._history.locate(uid)
            with host._guard:
                project, current = scope()
                if (session.agent_uid, session.owner_id, session.permission_revision) != (
                        current.agent_uid, current.owner_id, current.permission_revision):
                    raise FrameworkError("session_denied")
                if request.mode == "before":
                    page = host._history.read_window(uid, limit=request.limit, through_sequence=request.sequence - 1)
                    return self._visual_page(host._read_event_projection(actor, project, current, page, preview=page.tail_incomplete), page)
                # Reuse normal read recovery. This can settle old unknown work;
                # it never re-executes the admitted command or its effects.
                host._recover_history(current)
                page = host._history.read_window(uid, limit=request.limit)
                events = host._read_event_projection(actor, project, current, page, preview=page.tail_incomplete)
                result = host._read_event_response(actor, project, current, page, events, host._read_event_live(uid))
                result.update(self.state(actor, project, current, page, request))
                return result
        except HistoryError as error:
            if str(error) == "conversation.cursor_ahead":
                raise FrameworkError("cursor_invalid") from error
            raise FrameworkError("history_unavailable") from error
        except STORAGE_FAILURES as error:
            raise FrameworkError("history_unavailable") from error

    @staticmethod
    def _visual_page(events, page):
        return {"events": events, "next_sequence": page.next_sequence, "has_more": False,
                "tail_incomplete": page.tail_incomplete}

    def state(self, actor, project, session, page, request):
        if page.has_more or page.tail_incomplete:
            return {}
        host = self._host
        facts = host._history.workbench_window_facts(session.conversation_id, tuple(request.receipt_ids))
        can_approve = host._session_allowed(actor, project, session, "approve")
        approvals = []
        if can_approve:
            for event in facts["approvals"]:
                pending = host._approvals.get(event["payload"].get("approval_id"))
                if (pending is not None and pending.status == "pending" and pending.context.actor == actor
                        and host._pending_inactive_status(pending) is None):
                    approvals.append(host._read_event_fields(actor, session, event, can_approve=True))
        terminal = facts["terminal"]
        if terminal is not None:
            if not project.logical:
                # Normal page projection attests to a legacy singleton only after
                # checking the text seed. The status summary claims no final item.
                from .project_archive_chats import _legacy_singleton
                if _legacy_singleton(terminal):
                    terminal = {**terminal, "payload": {key: terminal["payload"][key]
                                for key in ("turn_id", "turn_epoch", "state")}}
            terminal = host._read_event_fields(actor, session, terminal, can_approve=False)
        receipts = []
        history_id = session.conversation_id
        for request_id, record in zip(request.receipt_ids, facts["receipts"], strict=True):
            receipt = None
            if record is not None:
                payload = record["payload"]
                if record["kind"] == "queue.state":
                    receipt = host._project_operation_receipt(QUEUE_RECEIPT, actor, request_id, record, history_id)
                elif payload.get("action") == "context.compact":
                    receipt = host._project_operation_receipt(CONTEXT_RECEIPT, actor, request_id, record, history_id)
                elif record["kind"] == "turn.command":
                    stamp = host._continuation_stamp(actor, project.project_id, history_id, session.agent_uid, session.owner_epoch)
                    if all(key not in payload or payload[key] == stamp for key in ("_continuation_owner", "_question_owner")):
                        receipt = host._read_event_fields(actor, session, record, can_approve=False)["payload"]
            receipts.append({"request_id": request_id, "receipt": receipt,
                             "missing": record is None and history_id not in host._unknown_history})
        context = facts["context"]
        return {"window_state": {**facts, "terminal": terminal, "approvals": approvals, "receipts": receipts,
                                 "context": None if context is None else host._read_event_fields(actor, session, context, can_approve=False)}}
