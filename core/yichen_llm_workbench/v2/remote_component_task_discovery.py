"""Scoped recovery pages over original RAM admissions and journal heads only.

One request scans at most 25 heads, not 25 matching tasks. Empty pages retain a
cursor. Catalog filename ordering is reused and eventually consistent: a new
filename behind the cursor appears on a later refresh, not in this traversal.
The original catalog still sorts all filenames; this is not a CPU/count bound
on its directory enumeration and never becomes an automatic History sweep.
"""
from __future__ import annotations

from typing import Literal

from pydantic import Field

from . import standard_port_contracts as p
from .contracts import TaskOriginEnvelope, WorkbenchV2Contract, canonical_sha256
from .remote_component_task_provenance import RemoteComponentTaskProvenance
from .remote_component_task_scope import REMOTE_COMPONENT_TASK_PORT_REF
from .standard_task_refs import task_ref_scope_payload
from .task_runtime_admission import (
    CurrentTaskAdmissionStatusRequest, CurrentTaskAdmissionStatusResponse,
    admission_status_response, read_root_admission, root_admission_from_event,
)


class RemoteComponentAdmissionSummary(CurrentTaskAdmissionStatusResponse):
    display: p.StandardTaskDisplaySnapshot | None = None


class RemoteComponentTaskListResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    operation: Literal["llm.task.list.result"] = "llm.task.list.result"
    tasks: tuple[p.StandardTaskSummary, ...] = Field(max_length=25)
    next_cursor: str | None = Field(default=None, pattern=p.PUBLIC_CURSOR_PATTERN)
    admissions: tuple[RemoteComponentAdmissionSummary, ...] = Field(max_length=25)
    source_incomplete: bool = False


def _cursor_hash(caller, phase):
    return canonical_sha256({"kind": "remote-component-admission-cursor.v1", "phase": phase,
        **task_ref_scope_payload(origin=caller.origin, task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF)})


def _cursor(caller, phase, last):
    return "cursor:" + _cursor_hash(caller, phase) + ":" + last


def _start(caller, cursor):
    if cursor is None:
        return "ram", None
    prefix, scope_hash, last = cursor.split(":")
    for phase in ("ram", "journal", "journal-start"):
        if prefix == "cursor" and scope_hash == _cursor_hash(caller, phase):
            if phase == "journal-start" and last == "0" * 64:
                return "journal", None
            if phase == "ram":
                return phase, "task-" + last
            if phase == "journal":
                return phase, last + ".jsonl"
    raise p.StandardPortProtocolError(p.StandardPortError(
        code="task_list_cursor_invalid", message="The recovery cursor does not belong to this caller.", retryable=False))


def list_remote_component_admissions(port, caller, request):
    if (caller.allowed_task_port_refs != (REMOTE_COMPONENT_TASK_PORT_REF,)
            or caller.remote_provenance is None):
        raise p.StandardPortAuthorizationError(p.StandardPortError(
            code="task_port_unauthorized", message="Caller lacks the required task scope.", retryable=False))
    budget = min(25, request.limit)
    phase, after = _start(caller, request.cursor)
    admissions, tasks, seen = [], [], set()
    source_incomplete = False
    coordinator, journal = port.coordinator, port.coordinator.journal

    def append(key, record, display=None):
        status_request = CurrentTaskAdmissionStatusRequest(schema_version="2.0", operation="llm.task.admission-status",
            task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF, caller_idempotency_key=key)
        status = admission_status_response(caller, status_request, record)
        identity = (key, status.execution_ref)
        if identity in seen:
            return
        seen.add(identity)
        admissions.append(RemoteComponentAdmissionSummary(**status.model_dump(), display=display))
        if record.state == "current":
            session = coordinator.get(record.execution_id)
            if (session is not None and port.visible(session, caller)
                    and (not request.lifecycle_states or session.lifecycle in request.lifecycle_states)
                    and (not request.terminal_dispositions or session.terminal_disposition in request.terminal_dispositions)):
                tasks.append(port.summary(session))

    if phase == "ram":
        pending, more = coordinator.unpublished_admission_page(caller,
            task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF, after_execution_id=after, limit=budget)
        for execution_id, key, record in pending:
            # An append exception does not prove that no complete head reached
            # disk. A valid head belongs in the journal phase instead.
            head = read_root_admission(journal, caller, task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF,
                caller_idempotency_key=key)
            if head is None or not head.admission_event_persisted:
                source_incomplete = True
                append(key, record)
        budget -= len(pending)
        if more:
            return RemoteComponentTaskListResponse(tasks=tuple(tasks), admissions=tuple(admissions),
                source_incomplete=source_incomplete,
                next_cursor=_cursor(caller, "ram", pending[-1][0][len("task-"):]))
        if budget == 0:
            return RemoteComponentTaskListResponse(tasks=tuple(tasks), admissions=tuple(admissions),
                source_incomplete=source_incomplete,
                next_cursor=_cursor(caller, "journal-start", "0" * 64))
        after = None

    page = journal.catalog(after_name=after, limit=budget)
    source_incomplete = source_incomplete or page.source_incomplete
    for entry in page.entries:
        try:
            event = entry.first_event
            submitted = p.StandardTaskSubmitRequest.model_validate(event.payload["request"], strict=False)
            origin = TaskOriginEnvelope.model_validate(event.payload["origin"], strict=False)
            if task_ref_scope_payload(origin=origin, task_port_ref=submitted.task_port_ref) != task_ref_scope_payload(
                    origin=caller.origin, task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF):
                continue
            historical = root_admission_from_event(event, caller,
                task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF,
                caller_idempotency_key=submitted.caller_idempotency_key)
            remote = RemoteComponentTaskProvenance.model_validate(event.payload["remote_provenance"], strict=False)
            expected = caller.remote_provenance
            if (remote.workspace_id, remote.member_id, remote.component_id) != (
                    expected.workspace_id, expected.member_id, expected.component_id):
                continue
            display = p.StandardTaskDisplaySnapshot.model_validate(event.payload["display"], strict=False)
            record = coordinator.admission_status(caller, CurrentTaskAdmissionStatusRequest(
                schema_version="2.0", operation="llm.task.admission-status", task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF,
                caller_idempotency_key=submitted.caller_idempotency_key), observed_admission=historical)
            append(submitted.caller_idempotency_key, record or historical, display)
        except (KeyError, TypeError, ValueError):
            # An invalid/unattributable head does not reveal its key or inputs.
            source_incomplete = True
            continue
    return RemoteComponentTaskListResponse(tasks=tuple(tasks), admissions=tuple(admissions),
        source_incomplete=source_incomplete,
        next_cursor=None if page.next_name is None else _cursor(caller, "journal", page.next_name[:-len(".jsonl")]))
