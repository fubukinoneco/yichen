"""Optional Beichen CapabilityExecutor adapter for a separately approved host."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from time import monotonic
from typing import Any, Literal

from pydantic import ValidationError

from ...capabilities.execution_evidence import ToolExecutionOriginKind
from ...capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ...capture_evidence import trusted_desktop_capture_scope
from ...connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER, NATIVE_RUNTIME_INSTANCE_ID
from ...contracts.capability import (
    CapabilityDefinition, CapabilityExposureMode, CapabilityPolicyDecision, CapabilityPolicyOutcome,
    CapabilitySideEffect, ToolExecutionRequest,
)
from ...contracts.event import ActorKind, EventType, SessionScope
from ...errors import HUB_CAPABILITY_ARGUMENTS_INVALID, HUB_CAPABILITY_POLICY_DENIED, HubRuntimeError
from .contract import Grant, JobPlan, JobRef, Scope
from .service import ComputerUseProgrammaticService


_GRANT_REQUIRED = "A current target-specific programmatic CU grant is required."


def programmatic_scope(context: ToolExecutionContext) -> Scope | None:
    root = context.root_event
    caller = context.execution_caller_binding()
    if (
        root is None or root.event_type != EventType.MESSAGE or root.event_id != context.event_id
        or not root.direct_user_interaction or root.source != context.source or root.actor != context.actor
        or root.session != context.session or root.source.adapter != NATIVE_RUNTIME_ADAPTER
        or root.source.instance_id != NATIVE_RUNTIME_INSTANCE_ID or root.source.module_id != NATIVE_CONNECTOR_ID
        or root.actor.kind != ActorKind.USER or root.session.scope != SessionScope.DIRECT
        or caller.origin_kind != ToolExecutionOriginKind.MODEL or caller.origin_operation_id is not None
        or caller.parent_operation_id is not None or context.monitoring_parent_invocation_id is not None
    ):
        return None
    stamp = root.source.metadata.get("beichen_trusted_host_scope")
    trusted = trusted_desktop_capture_scope(stamp)
    source = root.source.metadata.get("source")
    source_metadata = source.get("metadata") if isinstance(source, dict) else None
    if (
        trusted is None or not isinstance(stamp, dict) or not isinstance(source_metadata, dict)
        or source_metadata.get("workspace_id") != trusted[1] or stamp["principal_id"] != root.actor.external_id
        or stamp["desktop_session_id"] != root.session.session_id
    ):
        return None
    return Scope(
        owner_id=trusted[0], principal_id=root.actor.external_id, workspace_id=trusted[1],
        source_instance=root.source.instance_id, session_id=root.session.session_id, run_id=str(context.run_id),
        worker_generation=trusted[2],
    )


@dataclass(frozen=True, slots=True)
class _Handler:
    action: Literal["start", "status", "cancel"]
    service: ComputerUseProgrammaticService
    resolve_grant: Callable[[ToolExecutionContext], Grant | None]

    def _grant(self, context: ToolExecutionContext) -> Grant | None:
        scope = programmatic_scope(context)
        try:
            grant = self.resolve_grant(context) if scope is not None else None
        except Exception:
            return None
        return grant if isinstance(grant, Grant) and grant.scope == scope and monotonic() < grant.expires_at else None

    def evaluate(
        self, request: ToolExecutionRequest, definition: CapabilityDefinition, context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        del request, definition
        if self._grant(context) is None:
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.DENY, code=HUB_CAPABILITY_POLICY_DENIED, message=_GRANT_REQUIRED,
            )
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        grant = self._grant(context)
        if grant is None:
            raise HubRuntimeError(HUB_CAPABILITY_POLICY_DENIED, _GRANT_REQUIRED)

        def current() -> bool:
            return not context.is_cancelled() and self._grant(context) == grant

        try:
            if self.action == "start":
                return self.service.start(grant, JobPlan.model_validate(arguments),
                                          operation_id=str(context.current_execution_id or ""), is_current=current)
            ref = JobRef.model_validate(arguments)
        except ValidationError as exc:
            raise HubRuntimeError(HUB_CAPABILITY_ARGUMENTS_INVALID, "Invalid bounded programmatic CU arguments.") from exc
        if self.action == "cancel":
            return self.service.cancel(grant, ref.job_id, is_current=current)
        return self.service.status(grant, ref.job_id, is_current=current)


class ProgrammaticComputerUseProvider:
    """No default registration. The host must supply live enrollment and disclosure."""

    provider_id = "beichen.computer_use_programmatic"

    def __init__(
        self, service: ComputerUseProgrammaticService, *, resolve_grant: Callable[[ToolExecutionContext], Grant | None],
    ) -> None:
        self._service = service
        self._resolve_grant = resolve_grant

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            self._registration("start", JobPlan.model_json_schema(), CapabilitySideEffect.EXTERNAL,
                               "Start a bounded declared plan on the host-approved external headless target. "
                               "Acceptance is not execution. Query this job ID for effect readback; never resubmit an unknown write."),
            self._registration("status", JobRef.model_json_schema(), CapabilitySideEffect.READ,
                               "Read the original programmatic Computer Use job receipt within its live authorization."),
            self._registration("cancel", JobRef.model_json_schema(), CapabilitySideEffect.NONE,
                               "Request that this programmatic Computer Use job stop. This does not undo dispatched effects."),
        )

    def _registration(
        self, action: Literal["start", "status", "cancel"], input_schema: dict[str, Any],
        effect: CapabilitySideEffect, description: str,
    ) -> CapabilityRegistration:
        handler = _Handler(action, self._service, self._resolve_grant)
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"{self.provider_id}.{action}", llm_name=f"beichen_computer_use_programmatic_{action}",
                exposure_mode=CapabilityExposureMode.CONTEXTUAL, input_schema=input_schema,
                output_schema={"type": "object"}, strict=False, side_effect=effect, description=description,
                timeout_seconds=3,
            ),
            handler=handler,
            guard=handler,
            manual_confirmation_only=action == "start",
        )
