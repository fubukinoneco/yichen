from __future__ import annotations

from collections.abc import Callable
from typing import Any

from .contracts import (
    ActorKind,
    CapabilityDefinition,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    InboundEvent,
    ToolExecutionRequest,
)
from .capabilities.policy import CapabilityPolicy
from .capabilities.provider import GovernanceCallerBinding, ToolExecutionContext
from .capabilities.execution_evidence import ToolExecutionOriginKind
from .automation_event_policy import (
    REGISTERED_AUTOMATION_SOURCE_INSTANCE,
    is_trusted_automation_system_event,
    is_trusted_automation_trigger_event,
)
from .governance.contracts import CORE_ADMIN_GROUP_ID, HardPermission
from .recovery.self_repair_policy import (
    RecoveryStateProvider,
    SELF_REPAIR_PROBE,
    active_self_repair_state,
    is_self_repair_capability,
    self_repair_event_activation,
)


# Request authority and later execution authority are separate. A human-rooted
# request cannot become self-origin by selecting a planner or a work state.
BEICHEN_OWNED_AUTOMATION_CAPABILITIES = {
    "beichen.schedule.create",
    "beichen.schedule.cancel",
    "beichen.schedule.update",
    "beichen.schedule.delete",
}


class BeichenAuthorizationCapabilityPolicy:
    def __init__(
        self,
        *,
        delegate: CapabilityPolicy | None = None,
        effect_authorizer: Callable[
            [GovernanceCallerBinding, HardPermission], Any
        ]
        | None = None,
        beichen_effect_authorizer: Callable[[HardPermission], Any]
        | None = None,
        requester_revalidator: Callable[[GovernanceCallerBinding], bool]
        | None = None,
        scheduled_effect_policy: Callable[[ToolExecutionContext, HardPermission | None], CapabilityPolicyDecision | None]
        | None = None,
        recovery_state_provider: RecoveryStateProvider | None = None,
    ) -> None:
        self._delegate = delegate
        self._effect_authorizer = effect_authorizer
        self._beichen_effect_authorizer = beichen_effect_authorizer
        self._requester_revalidator = requester_revalidator
        self._scheduled_effect_policy = scheduled_effect_policy
        self._recovery_state_provider = recovery_state_provider

    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        self_repair = active_self_repair_state(self._recovery_state_provider)
        event_activation = self_repair_event_activation(
            getattr(context, "root_event", None)
        )
        if event_activation is not None and (
            self_repair is None or event_activation != self_repair["activation_id"]
        ):
            return _deny(
                "beichen_self_repair_activation_expired",
                "This self-repair activation is no longer current.",
            )
        if self_repair is not None:
            if (
                not is_self_repair_capability(definition)
                or request.capability_id != definition.capability_id
                or request.llm_name != definition.llm_name
                or (
                    request.arguments != {}
                    if definition.capability_id == SELF_REPAIR_PROBE
                    else (
                        set(request.arguments) != {"effect_confirmed"}
                        or request.arguments.get("effect_confirmed") is not True
                    )
                )
            ):
                return _deny(
                    "beichen_self_repair_capability_denied",
                    "Active self-repair permits only the fixed basic-store probe and recovery.",
                )
            # Entering the owner-controlled recovery state already authorizes
            # this fixed operation. It never confers a governance/admin role.
            if self._delegate is not None:
                return self._delegate.evaluate(request, definition, context)
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        if definition.capability_id == "beichen.personality.update":
            return _deny(
                "beichen_personality_governance_required",
                "Personality changes require the immutable proposal and vote workflow.",
            )
        hard_permission = _hard_permission(definition)
        event = getattr(context, "root_event", None)
        registered_origin = (
            isinstance(event, InboundEvent) and event.source.instance_id == REGISTERED_AUTOMATION_SOURCE_INSTANCE
        )
        if registered_origin:
            scheduled_decision = (
                self._scheduled_effect_policy(context, hard_permission)
                if self._scheduled_effect_policy is not None else None
            )
            if scheduled_decision is not None:
                if scheduled_decision.outcome == CapabilityPolicyOutcome.ALLOW and self._delegate is not None:
                    return self._delegate.evaluate(request, definition, context)
                return scheduled_decision
            return _deny(
                "beichen_automation_registration_not_current",
                "The plan's registered authority could not be verified.",
            )
        if hard_permission is not None:
            plan_management = (
                definition.capability_id in BEICHEN_OWNED_AUTOMATION_CAPABILITIES
                and hard_permission == HardPermission.AUTOMATION_MANAGE
            )
            self_origin = _trusted_beichen_automation_context(context)
            if plan_management and self_origin:
                # A real internal Beichen request may manage its own plans.
                # This grants no authority to the plan's eventual tool effects.
                if self._delegate is not None:
                    return self._delegate.evaluate(request, definition, context)
                return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
            binding = getattr(context, "governance_caller_binding", None)
            if plan_management and not _resolved_human_request(context, binding):
                return _deny(
                    "beichen_automation_requester_unverified",
                    "The plan request has no verified social-governance requester. "
                    "Planner text and work state cannot establish identity.",
                )
            delegated_request = (
                plan_management and binding.permission_group_id != CORE_ADMIN_GROUP_ID
            )
            if delegated_request:
                try:
                    requester_current = (
                        self._requester_revalidator is not None
                        and self._requester_revalidator(binding) is True
                    )
                except Exception:
                    requester_current = False
                if not requester_current:
                    return _deny(
                        "beichen_automation_requester_not_current",
                        "The current social-governance requester could not be verified. "
                        "A work-state or planner change cannot establish authority.",
                    )
            beichen_owned = self_origin or delegated_request
            authorizer_unavailable = (
                self._beichen_effect_authorizer is None
                if beichen_owned
                else binding is None or self._effect_authorizer is None
            )
            if authorizer_unavailable:
                return _deny(
                    "beichen_governance_authorization_unavailable",
                    "Current governance authority could not be verified.",
                )
            else:
                try:
                    if beichen_owned:
                        assert self._beichen_effect_authorizer is not None
                        effect_decision = self._beichen_effect_authorizer(
                            hard_permission
                        )
                    else:
                        assert binding is not None
                        assert self._effect_authorizer is not None
                        effect_decision = self._effect_authorizer(
                            binding,
                            hard_permission,
                        )
                except Exception:
                    return _deny(
                        "beichen_governance_authorization_unavailable",
                        "Current governance authority could not be verified.",
                    )
                if not _effect_decision_allowed(effect_decision):
                    return _deny(
                        _effect_decision_text(
                            effect_decision,
                            "code",
                            "beichen_automation_delegation_disabled"
                            if delegated_request
                            else "beichen_automation_core_request_denied"
                            if plan_management
                            else "beichen_governance_effect_denied",
                        ),
                        _effect_decision_text(
                            effect_decision,
                            "reason",
                            "The current Beichen core-execution switch does not permit "
                            "this non-core plan request. Work state does not change "
                            "social identity or permissions."
                            if delegated_request
                            else "This plan request needs current social core-administrator "
                            "authority. Work state does not change identity or permissions."
                            if plan_management
                            else "Current social-governance authority denied this effect. "
                            "Work state does not change identity or permissions.",
                        ),
                    )
        # The current speaker is not the owner of this capability surface.
        # Connector reply_policy may suppress a reply, but it must not hide
        # Beichen's tools or block ordinary tool/protocol execution. Genuine
        # side effects were checked above through their canonical action.
        if self._delegate is None:
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.ALLOW
            )
        return self._delegate.evaluate(request, definition, context)

def _hard_permission(
    definition: CapabilityDefinition,
) -> HardPermission | None:
    action_ref = definition.canonical_action_ref
    if action_ref is None:
        return None
    try:
        return HardPermission(action_ref)
    except ValueError:
        return None


def _resolved_human_request(
    context: ToolExecutionContext,
    binding: GovernanceCallerBinding | None,
) -> bool:
    event = getattr(context, "root_event", None)
    return (
        isinstance(binding, GovernanceCallerBinding)
        and isinstance(event, InboundEvent)
        and event.actor.kind == ActorKind.USER
        and event.event_id == context.event_id
        and event.source == context.source
        and event.actor == context.actor
        and event.session == context.session
        and binding.run_id == context.run_id
    )


def _trusted_beichen_automation_context(context: ToolExecutionContext) -> bool:
    event = getattr(context, "root_event", None)
    if (
        not isinstance(event, InboundEvent)
        or event.event_id != getattr(context, "event_id", None)
        or event.source != getattr(context, "source", None)
        or event.actor != getattr(context, "actor", None)
        or event.session != getattr(context, "session", None)
    ):
        return False
    if is_trusted_automation_system_event(event):
        return True
    caller = getattr(context, "caller_binding", None)
    operation_id = None
    if (
        caller is not None
        and caller.origin_kind == ToolExecutionOriginKind.AUTOMATION
        and caller.origin_operation_id is not None
        and caller.trusted_binding_ref == f"free-plan:{caller.origin_operation_id}"
        and caller.source_adapter == event.source.adapter
        and caller.source_instance_id == event.source.instance_id
    ):
        operation_id = caller.origin_operation_id
    return is_trusted_automation_trigger_event(
        event, script_operation_id=operation_id,
    )


def _effect_decision_allowed(decision: Any) -> bool:
    if isinstance(decision, bool):
        return decision
    return getattr(decision, "allowed", False) is True


def _effect_decision_text(
    decision: Any,
    field: str,
    fallback: str,
) -> str:
    value = getattr(decision, field, None)
    return value if isinstance(value, str) and value.strip() else fallback


def _deny(code: str, message: str) -> CapabilityPolicyDecision:
    return CapabilityPolicyDecision(
        outcome=CapabilityPolicyOutcome.DENY,
        code=code,
        message=message,
    )
