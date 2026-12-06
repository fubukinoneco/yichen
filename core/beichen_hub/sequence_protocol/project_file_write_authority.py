"""Local publication guard for one staged project Skill file creation.

Not a wire operation. A transport that can retire before publication has
finished must never use this guard to turn a positive check into a token.
"""
from contextlib import ExitStack, contextmanager

from core.shared.project_skill_file_wire import CREATE_CAPABILITY, CreateText
from ..automation_event_policy import is_trusted_automation_system_event, is_trusted_automation_trigger_event
from ..capabilities.execution_evidence import ToolExecutionOriginKind
from ..capabilities.provider import ToolExecutionContext
from ..contracts import ActorKind, CapabilitySideEffect, HubLifecycleStatus, canonical_json_hash
from ..governance import (BEICHEN_SOFTWARE_PRINCIPAL, CORE_ADMIN_GROUP_ID, EffectAuthorizationDecision,
                          EffectAuthorizationRequest, HardPermission, PrincipalRef)
from .caller_access import CallerAccessTarget
from .project_file_reader import _deny, _project_material


def _principal(binding, parent):
    event = parent.root_event
    if parent.managed_child_binding is not None:
        _deny()  # An ancestor is not the native invocation's original parent.
    if event.actor.kind == ActorKind.USER:
        if binding.permission_group_id == CORE_ADMIN_GROUP_ID and binding.principal_id and binding.governance_revision:
            return PrincipalRef.person(binding.principal_id)
    elif binding.principal_id is None and (
            is_trusted_automation_system_event(event) or is_trusted_automation_trigger_event(event)):
        return BEICHEN_SOFTWARE_PRINCIPAL
    _deny()


def _take(stack, lock):
    if not lock.acquire(False):
        _deny()
    stack.callback(lock.release)


@contextmanager
def _hold_run_rows(repository):
    # This guard does not mutate the database. A declined publication is
    # not a storage failure and must not degrade the database health report.
    declined = None
    with repository._database.transaction(admission_timeout_seconds=0.05):
        try:
            yield
        except ValueError as error:
            declined = error
    if declined is not None:
        raise declined


@contextmanager
def hold_original_child(app, context, *, registration, staged):
    """Serialize exact execution retirement, durable child cancellation and Skill withdrawal."""
    call = getattr(context, "current_execution_request", None)
    if (type(context) is not ToolExecutionContext or type(staged) is not CreateText
            or call is None or call.capability_id != CREATE_CAPABILITY or call.side_effect != CapabilitySideEffect.WRITE
            or call.execution_id != context.current_execution_id or call.run_id != context.run_id
            or call.invocation_id != context.invocation_id or call.runtime_generation != context.runtime_generation
            or context._project_create_hold is None
            or call.arguments_hash != canonical_json_hash(call.arguments) or CreateText.model_validate(call.arguments) != staged
            or context.provider_invocation_admitted_at is None
            or context.execution_caller_binding().origin_kind != ToolExecutionOriginKind.MODEL):
        _deny()
    owner, access, author = app.managed_skill_owner, app.sequence_resources_access, app.tool_package_author
    service = owner.service
    runtime = service._runtime_provider()
    with ExitStack() as fences:
        check_execution = fences.enter_context(context._project_create_hold(call))
        _take(fences, runtime._lock)
        coordinator = runtime._coordinator
        if coordinator is None or runtime.lifecycle_status != HubLifecycleStatus.RUNNING:
            _deny()
        _take(fences, coordinator._condition)
        if (coordinator._stopping or not coordinator._generation_active
                or context.run_id not in coordinator._active_runs or coordinator.generation != context.runtime_generation):
            _deny()
        _take(fences, access.workbench_edit_visibility_fence())
        _take(fences, author._lock)
        # Run transitions can also arrive directly from the durable state
        # owner, not just via coordinator.cancel(). Hold the actual writer.
        fences.enter_context(_hold_run_rows(service._repository))
        req, head, source, proof = _project_material(app, context)
        child = service.original_monitoring_record(context.run_id)
        binding = child.managed_child_binding
        if (proof != registration or child.execution_lease_id is None or child.root_event != context.root_event
                or child.state.current_invocation_id != context.invocation_id or binding is None
                or not access.allows("beichen", CallerAccessTarget(kind="skill", id=req.binding_ref), "use")
                or not owner.allows_current_use(head.definition, context) or context.begin_effect() is not None):
            _deny()
        parent = service.original_monitoring_record(binding.parent_run_id)
        principal = _principal(binding, parent)
        yield source, principal, binding, check_execution


@contextmanager
def hold_project_skill_create(app, context, *, registration, staged, hold_native_core):
    """Same-process composition; the desktop production writer holds governance itself."""
    with hold_original_child(app, context, registration=registration, staged=staged) as admitted:
        source, principal, binding, check_execution = admitted
        request = EffectAuthorizationRequest(principal=principal, permission=HardPermission.WORKSPACE_WRITE)
        with hold_native_core(source["owner_person_id"], source["workspace_id"], request) as decision:
            if (type(decision) is not EffectAuthorizationDecision or decision.allowed is not True
                    or decision.principal != principal or decision.group_id != CORE_ADMIN_GROUP_ID
                    or decision.governance_revision < (binding.governance_revision or 1)):
                _deny()
            check_execution()
            yield
