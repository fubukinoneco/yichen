from __future__ import annotations

from ..authz import BeichenAuthorizationCapabilityPolicy
from ..capabilities.provider import ToolExecutionContext
from ..contracts import (
    CapabilityDefinition, CapabilityPolicyOutcome, CapabilitySideEffect,
    ToolExecutionRequest, canonical_json_hash,
)
from ..governance import HardPermission


class CurrentNodeActionAuthorizer:
    """Adapter to the same current Beichen M4 policy used by ordinary tools."""

    def __init__(self, policy: BeichenAuthorizationCapabilityPolicy) -> None:
        self.policy = policy

    def __call__(self, context: ToolExecutionContext, action: str) -> str | None:
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
            return "beichen_governance_authorization_unavailable"
        try:
            HardPermission(action)
        except ValueError:
            return "beichen_governance_action_unknown"
        definition = CapabilityDefinition(
            capability_id="beichen.sequence.owner_effect", llm_name="beichen_sequence_owner_effect",
            description="Current action check for an installed node owner; not a callable registry entry.",
            input_schema={"type": "object"}, output_schema={"type": "object"},
            canonical_action_ref=action, side_effect=CapabilitySideEffect.PROCESS,
        )
        request = ToolExecutionRequest(
            execution_id=context.current_execution_id, run_id=context.run_id,
            invocation_id=context.invocation_id,
            tool_call_id=f"call_{canonical_json_hash({'operation': context.current_execution_id, 'action': action})[:32]}",
            item_index=0, capability_id=definition.capability_id, llm_name=definition.llm_name,
            side_effect=definition.side_effect, arguments={}, arguments_hash=canonical_json_hash({}),
            catalog_generation=context.catalog_snapshot.generation,
            catalog_hash=context.catalog_snapshot.catalog_hash,
            runtime_generation=context.runtime_generation,
        )
        decision = self.policy.evaluate(request, definition, context)
        return None if decision.outcome == CapabilityPolicyOutcome.ALLOW else decision.code or "beichen_governance_effect_denied"
