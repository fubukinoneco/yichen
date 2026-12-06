"""Original-owner admission identity and passive, bounded same-key lookup.

An admission record never authorizes a worker. Only the current coordinator can
dispatch after its original admission sequence succeeds; historical roots are
read-only even when they contain a complete admission event.
"""
from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Literal

from pydantic import Field, field_validator

from .business_journal import JournalError
from .contracts import TaskOriginEnvelope, WorkbenchV2Contract, canonical_sha256
from .identity_contracts import REFERENCE_PATTERN
from .standard_port_contracts import StandardPortError, StandardTaskSubmitRequest
from .standard_task_refs import public_task_ref, task_ref_scope_payload


def root_admission_identity(caller, *, task_port_ref, caller_idempotency_key):
    return "task-" + canonical_sha256({
        "kind": "current-root-admission.v1",
        **task_ref_scope_payload(origin=caller.origin, task_port_ref=task_port_ref),
        "caller_idempotency_key": caller_idempotency_key,
    })


@dataclass
class CurrentRootAdmission:
    execution_id: str
    submission_sha256: str | None
    state: str = "unknown"
    session: Any = None
    worker_submitted: bool | None = False
    dispatch_phase: str = "not_attempted"
    error_code: str | None = "task_admission_unknown"
    admission_event_persisted: bool = False


class CurrentTaskAdmissionUnavailable(RuntimeError):
    def __init__(self, record):
        self.record = record
        super().__init__(record.error_code or "task_admission_unavailable")


class CurrentTaskAdmissionStatusRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.admission-status"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)

    @field_validator("caller_idempotency_key")
    @classmethod
    def visible_key(cls, value):
        if not all(33 <= ord(character) <= 126 for character in value):
            raise ValueError("admission key must be visible ASCII")
        return value


class CurrentTaskAdmissionStatusResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    operation: Literal["llm.task.admission-status.result"] = "llm.task.admission-status.result"
    caller_idempotency_key: str
    task_port_ref: str
    execution_ref: str
    state: Literal["not_found", "current", "historical", "unavailable", "unknown"]
    worker_submitted: bool | None
    dispatch_phase: Literal["not_attempted", "attempted", "submitted", "unknown"]
    error: StandardPortError | None


def read_root_admission(journal, caller, *, task_port_ref, caller_idempotency_key):
    """Read only the exact deterministic root's first bounded record.

    Missing data is not execution evidence. No catalog scan, repair, write or
    dispatch follows this lookup; an unreadable/partial root blocks this key.
    """
    execution_id = root_admission_identity(caller, task_port_ref=task_port_ref,
        caller_idempotency_key=caller_idempotency_key)
    try:
        page = journal.read(execution_id, limit=1, scan_limit=1)
    except FileNotFoundError:
        return None
    except (OSError, JournalError, ValueError):
        return CurrentRootAdmission(execution_id, None, worker_submitted=None, dispatch_phase="unknown")
    if not page.events:
        return CurrentRootAdmission(execution_id, None, worker_submitted=None, dispatch_phase="unknown")
    try:
        return root_admission_from_event(page.events[0], caller, task_port_ref=task_port_ref,
            caller_idempotency_key=caller_idempotency_key)
    except (KeyError, TypeError, ValueError):
        return CurrentRootAdmission(execution_id, None, worker_submitted=None, dispatch_phase="unknown")


def root_admission_from_event(event, caller, *, task_port_ref, caller_idempotency_key):
    """Verify a catalog head with the same exact-key contract as status lookup."""
    execution_id = root_admission_identity(caller, task_port_ref=task_port_ref,
        caller_idempotency_key=caller_idempotency_key)
    if (event.location.kind != "task_admitted" or event.location.sequence != 1
            or event.location.execution_id != execution_id
            or event.location.root_execution_id != execution_id
            or event.location.parent_execution_id is not None):
        raise ValueError("not a root admission")
    origin = TaskOriginEnvelope.model_validate(event.payload["origin"], strict=False)
    request = StandardTaskSubmitRequest.model_validate(event.payload["request"], strict=False)
    if (task_ref_scope_payload(origin=origin, task_port_ref=request.task_port_ref)
            != task_ref_scope_payload(origin=caller.origin, task_port_ref=task_port_ref)
            or request.caller_idempotency_key != caller_idempotency_key):
        raise ValueError("root admission scope mismatch")
    from .task_runtime_attachments import task_submission_sha256, validate_historical_attachment
    metadata = event.payload.get("tool_attachment")
    if "tool_attachment" in event.payload:
        if metadata is None:
            raise ValueError("historical temporary tool metadata is incomplete")
        validate_historical_attachment(metadata, caller, request)
    return CurrentRootAdmission(execution_id, task_submission_sha256(request, metadata), state="historical",
        worker_submitted=None, dispatch_phase="unknown", error_code="task_admission_historical",
        admission_event_persisted=True)


def admission_status_response(caller, request, record):
    execution_id = root_admission_identity(caller, task_port_ref=request.task_port_ref,
        caller_idempotency_key=request.caller_idempotency_key)
    return CurrentTaskAdmissionStatusResponse(
        caller_idempotency_key=request.caller_idempotency_key, task_port_ref=request.task_port_ref,
        execution_ref=public_task_ref(origin=caller.origin, task_port_ref=request.task_port_ref,
            execution_id=execution_id),
        state="not_found" if record is None else record.state,
        worker_submitted=False if record is None else record.worker_submitted,
        dispatch_phase="unknown" if record is None else record.dispatch_phase,
        error=None if record is not None and record.state == "current" else StandardPortError(
            code="task_admission_not_found" if record is None else record.error_code or "task_admission_unknown",
            message="No current executable admission was established for this key.", retryable=False))
