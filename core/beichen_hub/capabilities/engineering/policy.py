from __future__ import annotations

from ...contracts import (
    CapabilityDefinition,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    ControlMode,
    ToolExecutionRequest,
)
from ...errors import HUB_ENGINEERING_WRITE_CONFIRMATION_REQUIRED, HubRuntimeError
from ..policy import CapabilityPolicy
from ..provider import ToolExecutionContext
from .scope import EngineeringScopeResolver


class EngineeringResourcePolicy:
    """Project physical document writes onto the existing hard-action policy."""

    def __init__(self, resolver: EngineeringScopeResolver) -> None:
        self.resolver = resolver
        self._policy: CapabilityPolicy | None = None

    def bind(self, policy: CapabilityPolicy) -> None:
        if self._policy is not None:
            raise ValueError("the engineering resource policy is already bound")
        self._policy = policy

    def require_write(self, request, definition, context) -> None:
        if self._policy is None or request is None:
            raise HubRuntimeError("HUB-ENGINEERING-RESOURCE-AUTHORIZATION-UNAVAILABLE",
                "The document write has no trusted resource authorization.",
                details={"disposition": "no_effect", "resource_effect_started": False})
        try:
            decision = self._policy.evaluate(request,
                definition.model_copy(update={"canonical_action_ref": "workspace.write"}), context)
        except Exception as exc:
            raise HubRuntimeError("HUB-ENGINEERING-RESOURCE-AUTHORIZATION-UNAVAILABLE",
                "Current document authority could not be verified.",
                details={"disposition": "no_effect", "resource_effect_started": False}) from exc
        if decision.outcome != CapabilityPolicyOutcome.ALLOW:
            raise HubRuntimeError(decision.code or "HUB-ENGINEERING-RESOURCE-WRITE-DENIED",
                decision.message or "Current authority does not permit this document write.",
                details={"disposition": "no_effect", "resource_effect_started": False})


class ResourceBoundEngineeringGuard:
    def __init__(self, resources: EngineeringResourcePolicy, delegate=None) -> None:
        self.resources, self.delegate = resources, delegate

    def evaluate(self, request, definition, context) -> CapabilityPolicyDecision:
        capability_id = definition.capability_id
        path = None
        if capability_id in {"engineering.documents.replace_text", "engineering.documents.append_text"}:
            resolver = self.resources.resolver
            relative = resolver._normalize_relative(request.arguments["path"])
            path = resolver.managed_relative_path(resolver.workspace_root / "documents" / relative, context.control_mode)
        elif capability_id in {"engineering.fs.write_text", "engineering.fs.replace_text", "engineering.fs.edit_text"}:
            path = request.arguments["path"]
        elif capability_id == "engineering.fs.extract_zip":
            path = request.arguments["destination"]
        if path is not None:
            try:
                with self.resources.resolver.operation(context, resource_check=lambda: self.resources.require_write(request, definition, context)):
                    self.resources.resolver.resolve(path, context.control_mode, for_write=True)
            except HubRuntimeError as exc:
                if exc.details.get("resource_effect_started") is not False:
                    raise
                return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code=exc.code, message=exc.message)
        return (self.delegate.evaluate(request, definition, context) if self.delegate is not None
                else CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW))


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
