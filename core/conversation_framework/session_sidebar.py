"""Read-only sidebar projection of the current native conversation host."""

from pydantic import Field

from core.yichen_llm_workbench.v2.conversations.agents import ACTIVE, AgentConflict

from .contracts import FrameworkError
from .wire import ObjectId, StrictModel


READ_SESSION_SIDEBAR = "conversation.framework.session.sidebar"
_PIN_LIMIT = 100
_STATES = {
    "queued": "queued", "waiting_approval": "waiting_approval", "unknown": "unconfirmed",
    "running": "running", "waiting_model": "running", "waiting_tool": "running", "cancelling": "running",
}
_PRIORITY = {"queued": 0, "unconfirmed": 1, "waiting_approval": 2, "running": 3}


class _Target(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0, le=2**53 - 1)


class _Read(StrictModel):
    pins: list[_Target] = Field(default_factory=list, max_length=_PIN_LIMIT)
    known_catalog_generation: int | None = Field(default=None, ge=0, le=2**53 - 1)


def _key(target):
    return target.project_id, target.conversation_id, target.owner_epoch


class SessionSidebar:
    def __init__(self, host):
        self._host = host
        self._turns: dict[tuple[str, str, int], dict[str, tuple[str, str, str]]] = {}

    def transition(self, context, turn_id, state):
        # The framework calls this under its guard after the agent lifecycle accepts the transition.
        target = _key(context.scope)
        status = _STATES.get(state)
        if status is not None:
            self._turns.setdefault(target, {})[context.agent_uid] = turn_id, context.history_id, status
        elif (turns := self._turns.get(target)) is not None:
            prior = turns.get(context.agent_uid)
            if prior is not None and prior[0] == turn_id:
                del turns[context.agent_uid]
                if not turns:
                    del self._turns[target]

    def forget(self, session):
        self._turns.pop(_key(session), None)

    def _session(self, actor, target):
        project_id, conversation_id, owner_epoch = target
        host = self._host
        project = host._catalog.state.projects.get(project_id)
        session = host._catalog.state.sessions.get(conversation_id)
        if (project is not None and not project.deleting and session is not None and session.state == "open"
                and session.project_id == project_id and session.owner_epoch == owner_epoch
                and host._session_allowed(actor, project, session, "read")):
            return project, session
        return None

    def _activity(self, turns):
        status = None
        for agent_uid, (turn_id, history_id, observed) in turns.items():
            try:
                agent = self._host._agents.owner_record(agent_uid)
            except AgentConflict:
                observed = "unconfirmed"
            else:
                if (agent is None or agent.last_turn_id != turn_id
                        or (observed != "unconfirmed" and agent.state not in ACTIVE)):
                    continue
                if history_id in self._host._unknown_history:
                    observed = "unconfirmed"
            if status is None or _PRIORITY[observed] > _PRIORITY[status]:
                status = observed
        return status

    def read(self, payload):
        host = self._host
        actor = host._actor()
        if not actor.core_admin:
            raise FrameworkError("actor_denied")
        request = _Read.model_validate(payload)
        with host._guard:
            host._open()
            activity = []
            projects = {}
            for target, turns in self._turns.items():
                pair = self._session(actor, target)
                if pair is not None and (status := self._activity(turns)) is not None:
                    project_id, conversation_id, owner_epoch = target
                    project, session = pair
                    activity.append({"project_id": project_id, "conversation_id": conversation_id,
                                     "owner_epoch": owner_epoch, "status": status,
                                     "session": host._session_view(actor, project, session)})
                    if not project.logical:
                        parent = host._catalog.state.projects.get(project.parent_project_id)
                        for item in (parent, project):
                            if (item is not None and not item.deleting and item.project_id not in projects
                                    and host._project_allowed(actor, item, "read")):
                                projects[item.project_id] = host._project_view(actor, item)
            generation = host._catalog.state.generation
            pinned = None
            if generation != request.known_catalog_generation:
                pinned = []
                for target in dict.fromkeys(_key(pin) for pin in request.pins):
                    if (pair := self._session(actor, target)) is not None:
                        pinned.append(host._session_view(actor, *pair))
            return {"workspace_id": actor.workspace_id, "catalog_generation": generation,
                    "activity": activity, "projects": list(projects.values()), "pinned": pinned}
