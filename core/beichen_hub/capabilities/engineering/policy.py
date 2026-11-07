from __future__ import annotations

from ...contracts import (
    CapabilityDefinition,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    ControlMode,
    ToolExecutionRequest,
)
from ...errors import HUB_ENGINEERING_WRITE_CONFIRMATION_REQUIRED
from ..provider import ToolExecutionContext
from .scope import EngineeringScopeResolver


class SensitiveEngineeringWriteGuard:
    def __init__(self, resolver: EngineeringScopeResolver) -> None:
        self.resolver = resolver

    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        del definition
        path = request.arguments.get("path")
        if (
            context.control_mode == ControlMode.PROJECT
            and isinstance(path, str)
            and self.resolver.is_sensitive_write(path)
        ):
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
                code=HUB_ENGINEERING_WRITE_CONFIRMATION_REQUIRED,
                message=(
                    "Writing a credential or API configuration requires "
                    "confirmation."
                ),
                confirmation_subject=f"write sensitive project file: {path}",
            )
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.ALLOW
        )
