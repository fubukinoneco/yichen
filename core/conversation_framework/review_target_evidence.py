"""Small, private facts for approval review, never grants or tool arguments."""

from collections import deque
from dataclasses import dataclass, field
from weakref import WeakKeyDictionary

from core.yichen_llm_workbench.v2.conversations.agents import ACTIVE, AgentConflict, AgentState

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES


_TARGET_LIMIT = 8
_CONVERSATION_OPERATIONS = frozenset({"status", "history", "agents", "send", "draft_send"})


@dataclass(slots=True)
class _TurnEffects:
    stamp: tuple[str, str, str]
    created: deque[tuple[str, str, int]] = field(default_factory=lambda: deque(maxlen=_TARGET_LIMIT))


class ReviewTargetEvidence:
    def __init__(self):
        self._by_binding = WeakKeyDictionary()

    def remember_creation(self, host, binding, context, record, *, turn_id=None) -> None:
        """Called under the owner lock, only on the first committed create path."""
        if (host._issued.get(binding) is not context or not host._direct_user_context(context)
                or record.operation != "session.create" or record.state != "done"
                or record.project_id != context.scope.project_id or record.conversation_id == context.scope.conversation_id):
            return
        try:
            agent = host._agents.owner_record(context.agent_uid)
            if (agent is None or agent.turn_id is None or agent.state not in ACTIVE
                    or agent.state is AgentState.CANCELLING or (turn_id is not None and turn_id != agent.turn_id)):
                return
            epoch = host._history.unsettled_turn_epoch(context.history_id, agent.turn_id)
            if epoch is None:
                return
            project, session = host._session(context.actor, record.project_id, record.conversation_id, "read")
        except (FrameworkError, AgentConflict, *STORAGE_FAILURES):
            return  # Missing optional evidence must not turn a committed creation into an unknown result.
        stamp = (agent.turn_id, epoch, context.approval_revision)
        effects = self._by_binding.get(binding)
        if effects is None or effects.stamp != stamp:
            effects = self._by_binding[binding] = _TurnEffects(stamp)
        effects.created.append((project.project_id, session.conversation_id, session.owner_epoch))

    def _observed_creation(self, host, context, turn_id, turn_epoch, target):
        stamp = (turn_id, turn_epoch, context.approval_revision)
        if not any(effects.stamp == stamp and target in effects.created and host._issued.get(binding) is context
                   for binding, effects in self._by_binding.items()):
            return None
        try:
            _, session = host._session(context.actor, target[0], target[1], "read")
        except (FrameworkError, *STORAGE_FAILURES):
            return None
        if session.owner_epoch != target[2]:
            return None
        return {"kind": "conversation_created_in_this_turn", "relationship": "same_project",
                "project_id": target[0], "conversation_id": target[1], "owner_epoch": target[2]}


def _requested_target(host, context, descriptor_ref, preview):
    if not host._direct_user_context(context):
        return None
    project_id, conversation_id, owner_epoch = (
        preview.get(key) for key in ("project_id", "conversation_id", "owner_epoch"))
    if (project_id != context.scope.project_id or type(conversation_id) is not str
            or conversation_id == context.scope.conversation_id or type(owner_epoch) is not int):
        return None

    from .local_history import local_history_ref
    from .workbench_conversation_control import ACTION_REFS

    # Never attach evidence to arbitrary tool input, lists, a different
    # operation's receipt, or a target implied by a title.
    if ACTION_REFS.get(descriptor_ref) not in _CONVERSATION_OPERATIONS and descriptor_ref != local_history_ref():
        return None
    return project_id, conversation_id, owner_epoch


def review_target_evidence(host, context, *, descriptor_ref, turn_id, turn_epoch, preview):
    """Only exact, still-readable targets in the review's direct owning turn qualify."""
    target = _requested_target(host, context, descriptor_ref, preview)
    if target is None:
        return None
    with host._guard:
        return host._review_target_effects._observed_creation(host, context, turn_id, turn_epoch, target)


def verified_target_reference(host, context, *, descriptor_ref, preview, user_intent):
    """A link can identify the requested target, but it cannot establish intent."""
    if user_intent is None or not user_intent.complete:
        return None
    target = _requested_target(host, context, descriptor_ref, preview)
    links = getattr(host, "_session_links", None)
    if target is None or links is None:
        return None
    project_id, conversation_id, owner_epoch = target
    link = links.matching_review_link(context.actor, project_id=project_id, conversation_id=conversation_id,
                                     owner_epoch=owner_epoch, user_messages=user_intent.messages)
    if link is None:
        return None
    return {"kind": "direct_user_workbench_link", "link": link, "project_id": project_id,
            "conversation_id": conversation_id, "owner_epoch": owner_epoch}
