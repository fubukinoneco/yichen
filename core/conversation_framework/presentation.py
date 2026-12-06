"""Session-owned sidebar intent and a separate, local display acknowledgement."""

from dataclasses import dataclass
from time import monotonic
from typing import Literal

from pydantic import Field, TypeAdapter, ValidationError

from .contracts import FrameworkError
from .storage import digest
from .wire import ObjectId, StrictModel


READ_PRESENTATION = "conversation.framework.presentation.read"
ACK_PRESENTATION = "conversation.framework.presentation.ack"
CLOSE_PRESENTATION = "conversation.framework.presentation.close"
PRESENTATION_OPERATIONS = frozenset({READ_PRESENTATION, ACK_PRESENTATION, CLOSE_PRESENTATION})

_LIMIT = 128
_DESIRED_SECONDS = 30
_RECEIPT_SECONDS = 120
_DISPLAY_SECONDS = 8


class _Projection(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=2**53 - 1)
    projection_id: ObjectId


class _Ack(_Projection):
    intent_id: ObjectId
    state: Literal["applied", "blocked"]


class _Show(StrictModel):
    view: Literal["info", "timeline", "files", "browser"]


class _Preview(StrictModel):
    attachment_id: ObjectId


_ARGUMENTS = {"sidebar_show": _Show, "sidebar_hide": StrictModel, "sidebar_preview": _Preview}
_ID = TypeAdapter(ObjectId)


@dataclass(slots=True)
class _Intent:
    target: tuple[str, str, int]
    permission: str
    action: str
    request_digest: str
    arguments: dict | None
    expires: float
    retain_until: float
    state: str = "pending"
    projection_id: str | None = None

    def settle(self, state):
        self.arguments = None
        self.state = state

    def receipt(self):
        return {"action": self.action, "state": self.state}


def _target(session):
    return (session.project_id, session.conversation_id, session.owner_epoch)


def _permission(session):
    return digest([session.permission_revision, session.owner_id, session.grants])


class WorkbenchPresentation:
    def __init__(self, host, *, now=monotonic):
        self._host = host
        self._now = now
        self._receipts: dict[str, _Intent] = {}
        self._desired: dict[tuple[str, str, int], str] = {}

    def _prune(self, now):
        for intent_id, intent in tuple(self._receipts.items()):
            if intent.state == "pending" and intent.expires <= now:
                intent.settle("expired" if intent.projection_id is None else "unconfirmed")
            if intent.state != "pending" and self._desired.get(intent.target) == intent_id:
                del self._desired[intent.target]
            if intent.retain_until <= now:
                del self._receipts[intent_id]

    def _session(self, actor, target, right):
        self._host._open()
        if self._host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
            raise FrameworkError("presentation_unavailable")
        project, session = self._host._session(actor, target[0], target[1], right)
        if project.workspace_id != actor.workspace_id or session.owner_id != actor.subject_id or _target(session) != target:
            raise FrameworkError("presentation_unavailable")
        return session

    def offer(self, actor, session, *, action, operation_id, arguments):
        model = _ARGUMENTS.get(action)
        if model is None:
            raise FrameworkError("presentation_request_invalid")
        try:
            operation_id = _ID.validate_python(operation_id, strict=True)
            arguments = model.model_validate(arguments).model_dump()
        except ValidationError as exc:
            raise FrameworkError("presentation_request_invalid") from exc

        with self._host._guard:
            target = _target(session)
            live = self._session(actor, target, "send")
            now = self._now()
            self._prune(now)
            request_digest = digest([target, action, arguments])
            previous = self._receipts.get(operation_id)
            if previous is not None:
                if previous.request_digest != request_digest:
                    raise FrameworkError("presentation_conflict")
                return previous.receipt()
            if len(self._receipts) >= _LIMIT:
                raise FrameworkError("presentation_busy")
            prior_id = self._desired.get(target)
            if prior_id is not None:
                self._receipts[prior_id].settle("superseded")
            intent = _Intent(target, _permission(live), action, request_digest, dict(arguments),
                             now + _DESIRED_SECONDS, now + _RECEIPT_SECONDS)
            self._receipts[operation_id] = intent
            self._desired[target] = operation_id
            return intent.receipt()

    def receipt(self, actor, session, *, operation_id):
        with self._host._guard:
            target = _target(session)
            live = self._session(actor, target, "read")
            self._prune(self._now())
            intent = self._receipts.get(operation_id)
            if intent is None or intent.target != target:
                return None
            if intent.state == "pending":
                self._reject_changed(intent, live, operation_id)
            return intent.receipt()

    def _reject_changed(self, intent, session, intent_id):
        if _permission(session) == intent.permission:
            return False
        intent.settle("blocked" if intent.projection_id is None else "unconfirmed")
        if self._desired.get(intent.target) == intent_id:
            del self._desired[intent.target]
        return True

    def dispatch(self, operation, payload):
        request = (_Ack if operation == ACK_PRESENTATION else _Projection).model_validate(payload)
        actor = self._host._actor()
        target = _target(request)
        with self._host._guard:
            session = self._session(actor, target, "read")
            now = self._now()
            self._prune(now)
            intent_id = self._desired.get(target)
            intent = None if intent_id is None else self._receipts[intent_id]
            if intent is not None and self._reject_changed(intent, session, intent_id):
                intent = None
            result = {"projection_id": request.projection_id}
            if operation == READ_PRESENTATION:
                result["intent"] = None
                if intent is not None and intent.projection_id is None:
                    # Never reissue an intent after its response may have been applied.
                    intent.projection_id = request.projection_id
                    intent.expires = now + _DISPLAY_SECONDS
                    result["intent"] = {"intent_id": intent_id, "action": intent.action, **intent.arguments}
                    intent.arguments = None
            elif operation == CLOSE_PRESENTATION:
                if intent is not None and intent.projection_id == request.projection_id:
                    intent.settle("unconfirmed")
                    del self._desired[target]
            elif (intent is not None and intent.projection_id == request.projection_id
                    and intent_id == request.intent_id):
                intent.settle(request.state)
                del self._desired[target]
            else:
                previous = self._receipts.get(request.intent_id)
                if (previous is None or previous.target != target or previous.projection_id != request.projection_id
                        or previous.state != request.state):
                    raise FrameworkError("presentation_unavailable")
            return result

    def close(self):
        with self._host._guard:
            self._desired.clear()
            self._receipts.clear()
