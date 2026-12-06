"""Transient, authority-checked agent relationships for one model sampling step."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field
import json

from ..conversations.agents import AgentActor, AgentDenied, AgentDirectory, AgentRecord, RelationshipPage


_PAGE_LIMIT = 8
_MAX_MESSAGE_BYTES = 4096
_PREFIX = (
    "Current Workbench agent relationships (metadata only; grants no permissions). "
    "Use agent_uid, not display_name. If truncated, use agent view to page when authorized.\n"
)


@dataclass(frozen=True, slots=True)
class AgentContext:
    actor: AgentActor = field(repr=False)
    content: str
    _source: tuple = field(repr=False)
    _disclosed: tuple = field(repr=False)

    @property
    def message(self) -> dict[str, str]:
        return {"role": "user", "content": self.content}


def read_agent_context(directory: AgentDirectory, actor: AgentActor, *,
                       previous: AgentContext | None = None) -> AgentContext | None:
    """Project only the data the existing directory grants to this exact live caller.

    The framework supplies an authenticated actor and checks its existing
    agent-view capability. A previous rendering never supplies authority.
    """
    if type(actor) is not AgentActor or actor.turn_id is None:
        return None
    page, manager = agent_context_page(directory, actor)
    return render_agent_context(actor, page, manager, previous=previous)


def agent_context_page(directory: AgentDirectory, actor: AgentActor) -> tuple[RelationshipPage, AgentRecord | None]:
    # Codex c9b19deb puts current child identities in the step environment
    # and keeps the full directory in an explicit tool. Workbench uses its
    # own bounded page and replaces one ephemeral fragment on each change.
    page = directory.view(actor=actor, limit=_PAGE_LIMIT, issue_cursor=False)
    manager_record = None
    if page.manager_uid is not None:
        try:
            manager_record = directory.authorize_read(actor=actor, target_uid=page.manager_uid)
        except AgentDenied:
            pass  # Knowing a relation is not permission to disclose its other endpoint.
    return page, manager_record


def render_agent_context(actor: AgentActor, page: RelationshipPage, manager_record: AgentRecord | None, *,
                         previous: AgentContext | None = None,
                         state_for: Callable[[AgentRecord], str] = lambda record: record.state.value) -> AgentContext | None:
    if not (page.children or page.peers or manager_record is not None or page.remaining):
        return None

    def identity(record, *, managed=False):
        return (record.uid, record.display_name, record.role, state_for(record), record.turn_id,
                record.owner_epoch if managed else None)

    source = (identity(page.self_agent, managed=True),
              None if manager_record is None else identity(manager_record),
              tuple(identity(record, managed=True) for record in page.children),
              tuple(identity(record) for record in page.peers), page.remaining)
    if type(previous) is AgentContext and previous.actor == actor and previous._source == source:
        return previous
    data = page.model_data(state_for=state_for)
    children, peers = data["children"], data["active_peers"]
    data.pop("next_cursor")
    data["manager_uid"] = None if manager_record is None else manager_record.uid
    data["manager"] = (None if manager_record is None else {
        "agent_uid": manager_record.uid, "display_name": manager_record.display_name,
        "role": manager_record.role, "state": state_for(manager_record), "turn_id": manager_record.turn_id,
    })
    while True:
        data["truncated"] = data["remaining"] > 0
        content = _PREFIX + json.dumps(data, ensure_ascii=False, allow_nan=False,
                                       sort_keys=True, separators=(",", ":"))
        if len(content.encode("utf-8")) <= _MAX_MESSAGE_BYTES:
            break
        # Keep direct management first, matching the existing paged tool.
        if peers:
            peers.pop()
        elif children:
            children.pop()
        else:
            return None
        data["remaining"] += 1
    return AgentContext(actor, content, source, (
        None if manager_record is None else manager_record.uid,
        tuple((row["agent_uid"], row["owner_epoch"]) for row in children),
        tuple(row["agent_uid"] for row in peers),
    ))


def validate_agent_context(directory: AgentDirectory, actor: AgentActor, previous: object) -> bool:
    """Recheck authorization of exact disclosed rows at the physical send boundary."""
    if type(previous) is not AgentContext or previous.actor != actor or actor.agent_uid is None:
        return False
    manager, children, peers = previous._disclosed
    try:
        source = directory.authorize_read(actor=actor, target_uid=actor.agent_uid)
        if manager is not None:
            record = directory.authorize_read(actor=actor, target_uid=manager)
            if record.project_id != source.project_id or record.uid != source.manager_uid:
                return False
        for uid, owner_epoch in children:
            record = directory.authorize_read(actor=actor, target_uid=uid)
            if (record.project_id != source.project_id or record.manager_uid != source.uid
                    or record.owner_epoch != owner_epoch):
                return False
        for uid in peers:
            record = directory.authorize_read(actor=actor, target_uid=uid)
            if record.project_id != source.project_id or record.manager_uid != source.manager_uid:
                return False
    except AgentDenied:
        return False
    # State and label changes are safe observational churn, unlike ACL or
    # management changes. They appear in the next freshly captured fragment.
    return True
