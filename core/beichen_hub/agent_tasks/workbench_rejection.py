"""Record explicit Workbench admission failures or confirmed task interruptions."""

from __future__ import annotations

from typing import Any, Protocol

from pydantic import ValidationError

from ..contracts.work_thread import LogicalWorkThreadRef
from ..errors import HubRuntimeError
from .contracts import AgentTaskStatus


class _AgentTaskService(Protocol):
    def get_task(self, task_id_or_correlation: str) -> Any | None:
        ...

    def settle_external_feedback(
        self,
        task_id_or_correlation: str,
        *,
        success: bool,
        result_summary: str | None = None,
        failure_summary: str | None = None,
    ) -> Any:
        ...


def record_workbench_submission_rejection(
    application: object,
    payload: object,
) -> dict[str, object]:
    """Persist one explicit submission rejection for later local feedback.

    This is intentionally not a Workbench terminal-report handler. The
    trusted Desktop calls it after a final submit rejection or an authenticated
    task lookup confirms restart interruption. Its shared
    delivery handler then submits the durable local feedback before confirming
    the rejection receipt.
    """

    local_task_id, owner_run_id, logical_ref, failure_summary = _parse_payload(
        payload
    )
    service = _agent_task_service(application)
    task = service.get_task(local_task_id)
    if task is None:
        raise HubRuntimeError(
            "beichen.agent_task_not_found",
            "The local Workbench task binding was not found.",
            retryable=True,
        )
    if (
        getattr(task, "owner_run_id", None) != owner_run_id
        or getattr(task, "logical_work_thread_ref", None) != logical_ref
        or getattr(task, "task_kind", None) != "workbench_task"
    ):
        raise _conflict(
            local_task_id,
            "The Workbench submission owner does not match.",
        )

    if getattr(task, "status", None) is AgentTaskStatus.WAITING:
        task = service.settle_external_feedback(
            local_task_id,
            success=False,
            failure_summary=failure_summary,
        )

    if getattr(task, "status", None) is AgentTaskStatus.FAILED:
        # A prior foreground, explicit rejection used the old synchronous
        # settlement path and intentionally has no pending feedback event.
        if getattr(task, "feedback_event_id", None) is None:
            return _accepted(local_task_id)
        if getattr(task, "failure_summary", None) == failure_summary:
            return _accepted(local_task_id)

    raise _conflict(
        local_task_id,
        "The Workbench submission rejection conflicts with the task state.",
    )


def _parse_payload(
    payload: object,
) -> tuple[str, str, LogicalWorkThreadRef, str]:
    expected_fields = {
        "local_task_id",
        "owner_run_id",
        "logical_work_thread_ref",
        "failure_summary",
    }
    if not isinstance(payload, dict) or set(payload) != expected_fields:
        raise ValueError("Workbench submission rejection payload is invalid.")
    local_task_id = payload["local_task_id"]
    owner_run_id = payload["owner_run_id"]
    failure_summary = payload["failure_summary"]
    if (
        not isinstance(local_task_id, str)
        or not local_task_id.strip()
        or not isinstance(owner_run_id, str)
        or not owner_run_id.strip()
        or not isinstance(failure_summary, str)
        or not failure_summary.strip()
    ):
        raise ValueError("Workbench submission rejection payload is invalid.")
    try:
        logical_ref = LogicalWorkThreadRef.model_validate(
            payload["logical_work_thread_ref"]
        )
    except ValidationError as error:
        raise ValueError("Workbench submission rejection payload is invalid.") from error
    return local_task_id, owner_run_id, logical_ref, failure_summary


def _agent_task_service(application: object) -> _AgentTaskService:
    runtime_state = getattr(application, "runtime_state", None)
    for owner in (runtime_state, application):
        for name in ("agent_tasks", "agent_task_service"):
            service = getattr(owner, name, None)
            if (
                service is not None
                and callable(getattr(service, "get_task", None))
                and callable(getattr(service, "settle_external_feedback", None))
            ):
                return service
    raise HubRuntimeError(
        "beichen.agent_task_service_unavailable",
        "The Beichen agent task feedback service is unavailable.",
        retryable=True,
    )


def _accepted(local_task_id: str) -> dict[str, object]:
    return {"accepted": True, "local_task_id": local_task_id}


def _conflict(local_task_id: str, message: str) -> HubRuntimeError:
    return HubRuntimeError(
        "beichen.agent_task_conflict",
        message,
        details={"task_id": local_task_id},
    )


__all__ = ["record_workbench_submission_rejection"]
