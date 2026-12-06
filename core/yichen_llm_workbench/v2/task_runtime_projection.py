"""Finite host-local views over original task owners and passive terminal history.

The native host supplies the authenticated personal source. This port cannot
submit work, restore a caller grant, acknowledge delivery or invoke a tool.
"""
from __future__ import annotations

from contextlib import nullcontext
from typing import Literal

from pydantic import Field, field_validator

from .contracts import OwnerRef, TaskLifecycleState, WorkbenchV2Contract
from .identity_contracts import REFERENCE_PATTERN
from .standard_port_contracts import StandardPortError, StandardPortProtocolError
from .task_runtime_state import RuntimeStateConflict


OPERATIONS = frozenset({"local.standard_task.list", "local.standard_task.get",
    "local.standard_task.control", "local.standard_task.report"})


class LocalTaskProjectionScope(WorkbenchV2Contract):
    principal_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    workspace_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    source_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    owner: OwnerRef


class LocalTaskListRequest(WorkbenchV2Contract):
    schema_version: Literal[1]
    provider_id: str | None = Field(default=None, min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    type_id: str | None = Field(default=None, min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    limit: int = Field(ge=1, le=200)


class LocalTaskReference(WorkbenchV2Contract):
    schema_version: Literal[1]
    provider_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    type_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    task_ref: str = Field(min_length=1, max_length=512, pattern=REFERENCE_PATTERN)
    owner_locator: None = None


class LocalTaskControlRequest(WorkbenchV2Contract):
    reference: LocalTaskReference
    expected_revision: str = Field(min_length=1, max_length=256)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    action: Literal["cancel"]

    @field_validator("caller_idempotency_key")
    @classmethod
    def visible_key(cls, value):
        if not all(33 <= ord(character) <= 126 for character in value):
            raise ValueError("control key must be visible ASCII")
        return value


def _fail(code):
    raise StandardPortProtocolError(StandardPortError(code="standard_task." + code,
        message="The original task owner cannot satisfy this local request.", retryable=False))


def _owned(port, scope):
    for session in port.sessions():
        binding = getattr(session.spec.caller, "producer_binding", None)
        if (binding is not None and session.spec.parent_execution_id is None
                and session.spec.caller.origin.owner == scope.owner
                and binding.owner_adapter == "workbench.component.v2"
                and binding.principal_id == scope.principal_id
                and binding.workspace_id == scope.workspace_id
                and binding.source_id == scope.source_id):
            yield session, binding


def _revision(session):
    if session.owner is not None:
        return _owner_revision(session.owner.snapshot().version)
    if session.terminal_business_sha256 is not None:
        return "terminal:" + session.terminal_business_sha256
    _fail("owner_unavailable")


def _owner_revision(version):
    return "owner:" + version.owner_epoch + ":" + str(version.revision)


def _projection(port, session, binding):
    with getattr(session, "changed", nullcontext()):
        return _projection_locked(port, session, binding)


def _projection_locked(port, session, binding):
    summary = port.summary(session)
    terminal = session.lifecycle is TaskLifecycleState.TERMINAL
    report = port.report(session) if terminal else None
    title = summary.display.display_title.encode("utf-8")[:256].decode("utf-8", errors="ignore").strip()
    return {"schema_version": 1, "provider_id": binding.provider_id,
        "type_id": binding.type_id, "type_version": binding.type_version,
        "task_ref": summary.execution_ref, "revision": _revision(session),
        "owner_locator": None, "owner_detail": None,
        "presentation_provenance": _presentation_provenance(session),
        "workspace_id": binding.workspace_id, "title": title,
        "state": summary.lifecycle_state.value,
        "phase": None if summary.phase is None else summary.phase.value,
        "terminal": terminal, "progress": None,
        "available_actions": [] if terminal or session.lifecycle is TaskLifecycleState.CANCELLING else ["cancel"],
        "receipt": None if report is None else {"receipt_ref": report.report_ref,
            "state": report.terminal_disposition.value},
        "created_at_unix_ms": summary.created_at_unix_ms,
        "updated_at_unix_ms": summary.updated_at_unix_ms}


def _presentation_provenance(session):
    # Only the trusted host-local projection carries actual member provenance.
    # It is passive presentation, never the task's runtime owner or authority.
    remote = getattr(session.spec.caller, "remote_provenance", None)
    if remote is None:
        return None
    return remote.model_dump(mode="json", exclude={"schema_version"})


def dispatch_local_task_projection(port, *, operation, scope, payload):
    if operation not in OPERATIONS or type(scope) is not LocalTaskProjectionScope:
        _fail("owner_denied")
    if scope.source_id != scope.workspace_id:
        _fail("owner_denied")
    if operation == "local.standard_task.list":
        request = LocalTaskListRequest.model_validate(payload, strict=False)
        matches = [(session, binding) for session, binding in _owned(port, scope)
            if (request.provider_id is None or binding.provider_id == request.provider_id)
            and (request.type_id is None or binding.type_id == request.type_id)]
        matches.sort(key=lambda item: (item[0].created_at, port.execution_ref(item[0])), reverse=True)
        return {"tasks": [_projection(port, session, binding)
            for session, binding in matches[:request.limit]], "has_more": len(matches) > request.limit}
    control = LocalTaskControlRequest.model_validate(payload, strict=False) if operation == "local.standard_task.control" else None
    reference = control.reference if control is not None else LocalTaskReference.model_validate(payload, strict=False)
    selected = next(((session, binding) for session, binding in _owned(port, scope)
        if binding.provider_id == reference.provider_id and binding.type_id == reference.type_id
        and port.execution_ref(session) == reference.task_ref), None)
    if selected is None:
        _fail("task_not_found")
    session, binding = selected
    if operation == "local.standard_task.report":
        report = port.report(session)
        if report is None:
            _fail("receipt_unavailable")
        return report.model_dump(mode="json")
    if control is None:
        return _projection(port, session, binding)
    # The coordinator rechecks the real version inside its original mutation
    # lock, then calls physical adapters only after releasing that lock.
    with port._lock:
        key = (scope.principal_id, scope.workspace_id, reference.task_ref, control.caller_idempotency_key)
        previous = port._local_projection_controls.get(key)
        if previous is not None:
            if previous != control:
                _fail("idempotency_conflict")
            return _projection(port, session, binding)
        if session.owner is None:
            _fail("action_unavailable")
        with session.changed:
            expected_version = session.owner.snapshot().version
            if _owner_revision(expected_version) != control.expected_revision:
                _fail("revision_conflict")
            if session.lifecycle in {TaskLifecycleState.TERMINAL, TaskLifecycleState.CANCELLING}:
                _fail("action_unavailable")
        try:
            changed = port.coordinator.cancel(session, "local_owner_cancelled", expected_version=expected_version)
        except RuntimeStateConflict:
            _fail("revision_conflict")
        if not changed:
            _fail("action_unavailable")
        port._local_projection_controls[key] = control
        return _projection(port, session, binding)
