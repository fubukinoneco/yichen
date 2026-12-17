"""In-memory consent for the native owner's bundled public web operations."""

from dataclasses import dataclass, replace

from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF

from .agents import ACTIVE, AgentState
from .contracts import FrameworkError
from .public_media_tools import DISCOVER_OPERATION, PUBLIC_MEDIA_REF
from .storage import STORAGE_FAILURES, digest


WEB_OPERATIONS = {WEB_SEARCH_DESCRIPTOR_REF: "public_search", WEB_OPEN_DESCRIPTOR_REF: "public_read",
                  PUBLIC_MEDIA_REF: DISCOVER_OPERATION}
WEB_CONSENT_PREVIEW = "public_web_consent"
_REVISION_PREFIX = "conversation.public-web-consent.v1:"


@dataclass(slots=True)
class _Consent:
    revocations: int = 0
    revision: str = ""
    approval_id: str | None = None
    approved: bool = False


class PublicWebConsent:
    def __init__(self, host):
        self._host = host
        self._scopes: dict[tuple[str, str | None], _Consent] = {}

    def _scope(self, context):
        host = self._host
        if context.beichen_cards or not host._local_host_command_context(context):
            return None
        try:
            project, session = host._bound_scope(context, "approve")
        except (FrameworkError, *STORAGE_FAILURES):
            return None
        if project.owner_id != context.actor.subject_id or session.owner_id != context.actor.subject_id:
            return None
        design = host.is_private_design(project.project_id, session.conversation_id)
        key = project.project_id, None if design else session.conversation_id
        scope = self._scopes.get(key)
        revision = _REVISION_PREFIX + digest([
            host._native_identity, key, context.actor.permission_revision, project.permission_revision,
            host._workspace_permission_policy(context.actor.workspace_id).revision,
            None if design else [session.permission_revision, session.owner_epoch],
            0 if scope is None else scope.revocations,
        ])
        return key, revision

    def preview(self, context, descriptor, policy):
        if (policy.disposition != "approvable" or policy.effect_revision != "conversation.public-web.v1"
                or type(policy.preview) is not dict or policy.preview.get("operation") != WEB_OPERATIONS[descriptor]
                or self._host._tool_approval_mode(context.scope.permission_mode, policy, context=context) != "user_approval"):
            return policy
        with self._host._guard:
            scope = self._scope(context)
            if scope is None:
                return policy
            key, revision = scope
            return replace(policy, effect_revision=revision, preview={**policy.preview,
                WEB_CONSENT_PREVIEW: "design_project" if key[1] is None else "conversation"})

    def _live_action(self, context, descriptor, arguments):
        host = self._host
        if descriptor not in context.tool_refs or not host._tool_ref_current(context, descriptor):
            return None
        policy, action_sha = host._tool_policy(context, descriptor, arguments)
        if not policy.effect_revision.startswith(_REVISION_PREFIX):
            return None
        scope = self._scope(context)
        if scope is None or scope[1] != policy.effect_revision:
            return None
        agent = host._agents.owner_record(context.agent_uid)
        if agent is None or agent.turn_id is None or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING:
            return None
        turn_epoch = next((epoch for turn_id, epoch, _ in host._history.unresolved_turns(context.history_id)
                           if turn_id == agent.turn_id), None)
        if turn_epoch is None:
            return None
        # The native scope supplements a prior consent, not an exact denial in this turn.
        denial_id = digest(["conversation.user-approval-denial.v1", action_sha, context.approval_revision,
                            host._effect_approval_revision(policy), policy.requires_human_approval, "user_approval",
                            agent.turn_id, turn_epoch])[:32]
        denied = host._human_denial_recorded(context.scope.conversation_id, denial_id, action_sha, agent.turn_id, turn_epoch)
        return *scope, action_sha, agent.turn_id, turn_epoch, denied

    def authorize(self, context, descriptor, arguments, exact):
        host = self._host
        if context.beichen_cards or not host._local_host_command_context(context):
            return exact()
        with host._guard:
            action = self._live_action(context, descriptor, arguments)
            if action is not None:
                key, revision, action_sha, turn_id, turn_epoch, denied = action
                if denied:
                    return InteractiveHardDenial("approval_denied")
                scope = self._scopes.setdefault(key, _Consent())
                pending = host._approvals.get(scope.approval_id) if scope.revision == revision else None
                if (pending is not None and pending.context == context and pending.review.ref == descriptor
                        and pending.review.action_sha256 == action_sha and (pending.turn_id, pending.turn_epoch) == (turn_id, turn_epoch)
                        and host._pending_current(pending)):
                    # The triggering action must still receive/consume its own approval and feedback.
                    return exact()
                if scope.revision == revision and scope.approved:
                    return True
                if pending is not None and pending.status == "pending" and host._pending_current(pending):
                    gate = host._approval_capability(pending, pending.original_arguments)
                    return InteractiveApprovalRequired(gate.decision,
                        self._peer_consumer(context, descriptor, arguments, action, pending.review.approval_id),
                        gate.denial_reason)

                # These two policies do no external work. Serialize first-card creation
                # across the eligible sessions so concurrent calls wait for its decision.
                result = exact()
                if isinstance(result, InteractiveApprovalRequired):
                    issued = next((item for item in host._approvals.values() if item.decision is result.decision), None)
                    if (issued is not None and issued.status == "pending" and issued.mode == "user_approval"
                            and issued.original_policy is not None and issued.original_policy.effect_revision == revision):
                        scope.revision, scope.approval_id, scope.approved = revision, issued.review.approval_id, False
                return result
        return exact()

    def _peer_consumer(self, context, descriptor, arguments, action, approval_id):
        used = False

        def consume():
            nonlocal used
            with self._host._guard:
                if used or self._live_action(context, descriptor, arguments) != action:
                    return False
                key, revision = action[:2]
                scope = self._scopes.get(key)
                if (scope is None or scope.revision != revision or scope.approval_id != approval_id
                        or not scope.approved):
                    return False
                used = True
                return True

        return consume

    def local_decision(self, pending):
        if pending.status != "approved" or not self._scoped_card(pending):
            return
        proof = self._scope(pending.context)
        if proof is None:
            return
        key, revision = proof
        scope = self._scopes.get(key)
        if (scope is not None and scope.revision == pending.original_policy.effect_revision == revision
                and scope.approval_id == pending.review.approval_id
                and self._host._tool_ref_current(pending.context, pending.review.ref)):
            scope.approved = True

    @staticmethod
    def _scoped_card(pending):
        return (pending.mode == "user_approval" and pending.review.ref in WEB_OPERATIONS
                and pending.original_policy is not None and pending.original_policy.effect_revision.startswith(_REVISION_PREFIX))

    def pending_is_stale(self, pending):
        if not self._scoped_card(pending):
            return False
        proof = self._scope(pending.context)
        return proof is None or proof[1] != pending.original_policy.effect_revision

    def revoke(self, project_id, conversation_id):
        for (project, conversation), scope in self._scopes.items():
            if project == project_id and (conversation_id is None or conversation is None or conversation == conversation_id):
                scope.revocations += 1
                scope.approval_id = None
                scope.approved = False

    def close(self):
        self._scopes.clear()
