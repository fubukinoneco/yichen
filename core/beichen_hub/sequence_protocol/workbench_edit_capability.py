"""Beichen's existing executor can explicitly issue one exact Workbench edit."""
from __future__ import annotations

from core.shared.sequence_edit_wire import EditReference

from ..authz import _trusted_beichen_automation_context
from ..capabilities.execution_evidence import ToolExecutionOriginKind
from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect, ControlMode, HubRunStatus
from ..governance.contracts import HardPermission
from .workbench_edits import _error


class WorkbenchEditGrantProvider:
    provider_id = "beichen.sequence.workbench_edit_grant"

    def __init__(self, edit_owner, authorize_issuer, shared_current, run_repository) -> None:
        self._owner = edit_owner
        self._authorize = authorize_issuer
        self._shared_current = shared_current
        self._repository = run_repository

    def load(self):
        definition = CapabilityDefinition(
            capability_id="beichen.tools.grant_workbench_edit",
            llm_name="beichen_grant_workbench_sequence_edit",
            description="Issue one temporary Workbench Sequence revision grant for the exact pending proposal and "
                        "candidate hash. Only a real Beichen software-origin run with live core-administrator authority "
                        "can grant it. This cannot open a disabled resource, execute code, or delegate again.",
            input_schema=EditReference.model_json_schema(),
            side_effect=CapabilitySideEffect.WRITE,
            canonical_action_ref=HardPermission.SYSTEM_SETTINGS.value,
            allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT),
        )
        return (CapabilityRegistration(definition=definition, handler=self),)

    def execute(self, arguments, context):
        def current():
            try:
                repository = self._repository()
                if (type(context) is not ToolExecutionContext or context.current_execution_id is None
                        or repository is None or context.is_cancelled() or not self._shared_current()
                        or not _trusted_beichen_automation_context(context)
                        or context.execution_caller_binding().origin_kind != ToolExecutionOriginKind.MODEL
                        or context.provider_invocation_admitted_at is None):
                    return False
                record = repository.get(context.run_id)
                return (record.state.status == HubRunStatus.RUNNING and record.root_event == context.root_event
                        and record.state.current_invocation_id == context.invocation_id
                        and record.execution_lease_id is not None
                        and record.execution_generation == context.runtime_generation
                        and record.managed_child_binding is None)
            except (ValueError, KeyError, RuntimeError, TypeError):
                return False

        owner = self._owner()
        if owner is None or not current() or context.begin_effect() is not None:
            raise _error()
        return owner.administration("grant", arguments, viewer=None, current=current,
            authorize_issuer=self._authorize, software_operation_id=str(context.current_execution_id))
