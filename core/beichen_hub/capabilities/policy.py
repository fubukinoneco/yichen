from __future__ import annotations

from typing import Protocol

from ..contracts import (
    CapabilityDefinition,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    ToolExecutionRequest,
)
from .provider import ToolExecutionContext


class CapabilityPolicy(Protocol):
    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        ...


class AllowAllCapabilityPolicy:
    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        del request, definition, context
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.ALLOW
        )
