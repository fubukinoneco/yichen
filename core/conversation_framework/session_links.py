"""Read-only desktop navigation references, not grants or conversation keys."""

import re
from base64 import urlsafe_b64decode, urlsafe_b64encode
from hashlib import sha256
from hmac import compare_digest
from urllib.parse import quote

from pydantic import Field

from core.shared.workbench_control_wire import workbench_conversation_link
from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.agents import AgentConflict, AgentDenied

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES, canonical
from .wire import ObjectId, StrictModel


COPY_SESSION_LINK = "conversation.framework.session.link.copy"
RESOLVE_SESSION_LINK = "conversation.framework.session.link.resolve"
SESSION_LINK_OPERATIONS = frozenset({COPY_SESSION_LINK, RESOLVE_SESSION_LINK})
# A native workspace ID may contain up to 256 Unicode characters. Even the
# longest canonical percent-encoded legacy address fits within this bound.
MAX_SESSION_LINK_LENGTH = 4096
_SHORT_PREFIX = "yichen://wb/"
_SHORT_PATTERN = r"yichen://wb/([A-Za-z0-9_-]{21}[AQgw])\.[A-Za-z0-9_-]{16}"
_SHORT = re.compile(_SHORT_PATTERN)
_SHORT_IN_TEXT = re.compile(r"(?<![A-Za-z0-9_./:-])" + _SHORT_PATTERN + r"(?![A-Za-z0-9_./%?&#=+:-])")
_LEGACY = re.compile(r"yichen://workbench/([A-Za-z0-9._~%\-]+)/[a-f0-9]{32}/([a-f0-9]{32})\?agent_uid=[a-f0-9]{32}")


class _Copy(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=2**53 - 1)


class _Resolve(StrictModel):
    link: str = Field(min_length=1, max_length=MAX_SESSION_LINK_LENGTH)


def _encode(value: bytes) -> str:
    return urlsafe_b64encode(value).decode("ascii").rstrip("=")


def short_session_link(project, session) -> str:
    # Keep all 128 ID bits for exact lookup. The separate tag detects stale
    # bindings; it is not a credential and never substitutes for an ACL check.
    uid = _encode(bytes.fromhex(session.conversation_id))
    tag = sha256(canonical(["yichen.workbench.link.v1", project.workspace_id, project.project_id,
                           session.conversation_id, session.owner_id, session.agent_uid, session.owner_epoch])).digest()[:12]
    return f"{_SHORT_PREFIX}{uid}.{_encode(tag)}"


class SessionLinks:
    def __init__(self, host):
        self._host = host

    def _target(self, actor, conversation_id):
        host = self._host
        session = host._catalog.state.sessions.get(conversation_id)
        if session is None or not host._feature(actor, "agent.read"):
            raise FrameworkError("session_link_unavailable")
        try:
            project, session = host._session(actor, session.project_id, conversation_id, "read")
        except FrameworkError:
            raise FrameworkError("session_link_unavailable") from None
        root = host._agents.owner_record(session.agent_uid)
        if (root is None or root.manager_uid is not None or root.creator_uid is not None
                or (root.project_id, root.subject_id, root.owner_epoch) !=
                    (project.project_id, session.owner_id, session.owner_epoch)):
            raise FrameworkError("session_link_unavailable")
        return project, session

    def matching_review_link(self, actor, *, project_id, conversation_id, owner_epoch, user_messages):
        """Verify only the requested target against bounded, authenticated current user text."""
        if not valid_object_id(conversation_id):
            return None
        uid = _encode(bytes.fromhex(conversation_id))
        links = [match[0] for message in user_messages for match in _SHORT_IN_TEXT.finditer(message) if match[1] == uid]
        if not links:
            return None
        host = self._host
        with host._guard:
            try:
                host._open()
                if host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                    return None
                project, session = self._target(actor, conversation_id)
            except (FrameworkError, AgentConflict, AgentDenied, *STORAGE_FAILURES):
                return None
            if (project.project_id, session.owner_epoch) != (project_id, owner_epoch):
                return None
            expected = short_session_link(project, session)
            return expected if any(compare_digest(expected, link) for link in links) else None

    def dispatch(self, operation, payload):
        host = self._host
        actor = host._actor()
        try:
            if operation == COPY_SESSION_LINK:
                request = _Copy.model_validate(payload)
                conversation_id = request.conversation_id
            elif operation == RESOLVE_SESSION_LINK:
                request = _Resolve.model_validate(payload)
                short = _SHORT.fullmatch(request.link)
                if short is not None:
                    conversation_id = urlsafe_b64decode(short[1] + "==").hex()
                else:
                    legacy = _LEGACY.fullmatch(request.link)
                    if legacy is None:
                        raise ValueError("invalid conversation reference")
                    if legacy[1] != quote(actor.workspace_id, safe=""):
                        raise FrameworkError("session_link_unavailable")
                    conversation_id = legacy[2]
            else:
                raise FrameworkError("operation_unsupported")
        except ValueError:
            raise FrameworkError("session_link_invalid") from None

        with host._guard:
            host._open()
            if host._actor() != actor or (host._resolve_bound_actor is not None
                    and host._resolve_bound_actor(actor.subject_id, actor.workspace_id) != actor):
                raise FrameworkError("session_link_unavailable")
            project, session = self._target(actor, conversation_id)
            if isinstance(request, _Copy):
                if (project.project_id, session.owner_epoch) != (request.project_id, request.owner_epoch):
                    raise FrameworkError("session_link_unavailable")
                return {"link": short_session_link(project, session)}

            expected = (short_session_link(project, session) if short is not None else
                        workbench_conversation_link(project.workspace_id, project.project_id,
                                                    session.conversation_id, session.agent_uid))
            if not compare_digest(expected, request.link):
                raise FrameworkError("session_link_unavailable")
            return {"session": host._session_view(actor, project, session)}
