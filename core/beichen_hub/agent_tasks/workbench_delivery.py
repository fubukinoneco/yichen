"""Submit one durable Workbench feedback event to its owner thread."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Callable, Literal

from ..contracts import LogicalWorkThreadStatus, SubmissionResult
from ..errors import HUB_WORK_THREAD_RELEASE_DENIED, HubRuntimeError
from .contracts import AgentTaskStatus
from .event_factory import (
    AgentTaskFeedback,
    AgentTaskFeedbackStatus,
    build_agent_task_feedback_event,
)

_OWNER_UNREAD=object()


@dataclass(frozen=True, slots=True)
class WorkbenchPostAckRelease:
    status: Literal["not_required", "pending", "released", "failed"]
    thread_status: str | None = None
    release_requested: bool | None = None
    error_code: str | None = None

    def as_dict(self) -> dict[str, object]:
        return {
            "status": self.status,
            "thread_status": self.thread_status,
            "release_requested": self.release_requested,
            "error_code": self.error_code,
        }


@dataclass(frozen=True, slots=True)
class WorkbenchFeedbackDelivery:
    submission: SubmissionResult
    post_ack_release: WorkbenchPostAckRelease


def has_pending_workbench_feedback(task: object) -> bool:
    """Whether a persisted Workbench feedback event still needs delivery."""

    return (
        getattr(task, "feedback_event_id", None) is not None
        and getattr(task, "feedback_accepted_at", None) is None
    )


def deliver_workbench_feedback(
    application: object,
    task_service: object,
    task: object,
    *,
    on_accepted: Callable[[SubmissionResult], None] | None = None,
    _pdi_submit: Callable | None = None,
    _owner_event: object = _OWNER_UNREAD,
) -> WorkbenchFeedbackDelivery:
    """Submit and acknowledge one durable Workbench task feedback event.

    The caller owns the trusted Desktop host-authority lifetime.  This helper
    only preserves the local delivery invariant: submit the deterministic
    feedback event, durably acknowledge it after admission, then release any
    waiting logical work thread.
    """

    feedback = feedback_from_task(task)
    if feedback is None or feedback.feedback_event_id is None:
        raise ValueError("Workbench feedback is not deliverable")
    root_event = owner_event_for_task(application, task) if _owner_event is _OWNER_UNREAD else _owner_event
    if root_event is None and getattr(task, "task_kind", None) == "workbench_task":
        raise HubRuntimeError(
            "beichen.workbench_feedback_owner_unavailable",
            "The original owner event is unavailable; feedback was not submitted.",
            retryable=True,
        )
    event=build_workbench_feedback_from_task(task,root_event)
    runtime = getattr(application, "runtime", None)
    submit_event = getattr(runtime, "submit_event_with_acceptance", None)
    if not callable(submit_event):
        raise HubRuntimeError(
            "beichen.runtime_not_started",
            "The Beichen runtime cannot atomically accept Workbench feedback.",
            retryable=True,
        )
    if _pdi_submit is not None:
        from .feedback_admission import _WorkbenchFeedbackAdmissionCheck
        event,check=runtime.prepare_workbench_feedback_admission(task,event)
        if not isinstance(check,_WorkbenchFeedbackAdmissionCheck):
            raise ValueError("Workbench feedback owner proof is unavailable")
        submission=_pdi_submit(event,check,on_accepted)
    else:
        from ..framework_pdi import admission_ack_for
        if root_event is not None and admission_ack_for(root_event) is not None:
            raise ValueError("Workbench PDI feedback requires its native derived basis")
        submission = submit_event(
            event,
            on_accepted=on_accepted,
            continuation_source_run_id=getattr(task, "owner_run_id", None),
        )
    if not isinstance(submission, SubmissionResult):
        raise TypeError("agent task feedback returned an invalid receipt")
    if not (submission.accepted or submission.duplicate):
        raise HubRuntimeError(
            "beichen.workbench_terminal_submit_failed",
            "The Workbench terminal feedback was not accepted.",
            retryable=True,
        )

    acknowledge_feedback = getattr(task_service, "acknowledge_feedback", None)
    if not callable(acknowledge_feedback):
        raise HubRuntimeError(
            "beichen.agent_task_service_unavailable",
            "The Beichen agent task feedback service is unavailable.",
            retryable=True,
        )
    acknowledged = acknowledge_feedback(
        getattr(task, "task_id"),
        feedback_event_id=event.event_id,
    )
    return WorkbenchFeedbackDelivery(
        submission=submission,
        post_ack_release=_retry_post_ack_release(application, acknowledged),
    )


def build_workbench_feedback_from_task(task:object,root_event:object|None):
    """Use the original factory and one original owner snapshot, without IO."""
    feedback=feedback_from_task(task)
    if feedback is None or feedback.feedback_event_id is None:
        raise ValueError("Workbench feedback is not deliverable")
    feedback = feedback.model_copy(update={
        "conversation_context": {
            "source_adapter": root_event.source.adapter[:128] if root_event else "",
            "source_instance": (root_event.source.instance_id or "")[:128] if root_event else "",
            "source_module": (root_event.source.module_id or "")[:128] if root_event else "",
            "session_scope": root_event.session.scope.value[:64] if root_event else "",
            "session_external_id": (root_event.session.external_id or "")[:256] if root_event else "",
            "actor_display_name": (root_event.actor.display_name or "")[:128] if root_event else "",
            "actor_external_id": (root_event.actor.external_id or "")[:256] if root_event else "",
        }
    })
    return build_agent_task_feedback_event(
        feedback,
        session=root_event.session if root_event is not None else None,
        execution=root_event.execution if root_event is not None else None,
        context_event=root_event,
    )


def _retry_post_ack_release(
    application: object,
    acknowledged: object,
) -> WorkbenchPostAckRelease:
    """Keep accepted feedback final even when owner-thread cleanup cannot finish."""

    if getattr(acknowledged, "logical_work_thread_ref", None) is None:
        return WorkbenchPostAckRelease(status="not_required")
    host_control = getattr(application, "work_thread_host_control", None)
    request_release = getattr(
        host_control,
        "request_goal_completion_release_if_ready",
        None,
    )
    if not callable(request_release):
        return WorkbenchPostAckRelease(
            status="failed",
            error_code="beichen.logical_work_threads_unavailable",
        )
    try:
        thread = request_release(getattr(acknowledged, "owner_run_id"))
    except HubRuntimeError as exc:
        if exc.code == HUB_WORK_THREAD_RELEASE_DENIED:
            return WorkbenchPostAckRelease(status="pending")
        return WorkbenchPostAckRelease(
            status="failed",
            error_code="beichen.workbench_post_ack_release_failed",
        )
    except Exception:
        return WorkbenchPostAckRelease(
            status="failed",
            error_code="beichen.workbench_post_ack_release_failed",
        )
    raw_thread_status = getattr(getattr(thread, "status", None), "value", None)
    thread_status = (
        raw_thread_status if isinstance(raw_thread_status, str) else None
    )
    release_requested = getattr(thread, "release_requested", None)
    return WorkbenchPostAckRelease(
        status=(
            "released"
            if raw_thread_status == LogicalWorkThreadStatus.RELEASED.value
            else "pending"
        ),
        thread_status=thread_status,
        release_requested=(
            release_requested if isinstance(release_requested, bool) else None
        ),
    )


def feedback_from_task(task: object) -> AgentTaskFeedback | None:
    """Project a local terminal task record to its bounded feedback payload."""

    status = getattr(task, "status", None)
    status_value = getattr(status, "value", status)
    terminal_disposition = getattr(task, "terminal_disposition", None)
    if terminal_disposition is not None:
        feedback_status = AgentTaskFeedbackStatus(terminal_disposition)
        result_summary = getattr(task, "result_summary", None)
        failure_summary = getattr(task, "failure_summary", None)
    elif status_value == AgentTaskStatus.SUCCEEDED.value:
        feedback_status = AgentTaskFeedbackStatus.COMPLETED
        result_summary = getattr(task, "result_summary", None)
        failure_summary = None
    elif status_value == AgentTaskStatus.FAILED.value:
        feedback_status = AgentTaskFeedbackStatus.FAILED
        result_summary = None
        failure_summary = getattr(task, "failure_summary", None)
    elif status_value == AgentTaskStatus.TIMED_OUT.value:
        feedback_status = AgentTaskFeedbackStatus.TIMED_OUT
        result_summary = None
        failure_summary = getattr(task, "failure_summary", None)
    else:
        return None
    finished_at = getattr(task, "finished_at", None)
    if finished_at is None:
        return None
    return AgentTaskFeedback(
        task_id=getattr(task, "task_id"),
        task_name=getattr(task, "task_name"),
        task_summary=getattr(task, "task_summary"),
        status=feedback_status,
        result_summary=result_summary,
        failure_summary=failure_summary,
        business_target_ref=getattr(task, "business_target_ref", None),
        occurred_at=finished_at,
        feedback_event_id=getattr(task, "feedback_event_id", None),
        related_to_hint=getattr(task, "related_to_hint", ""),
        feedback_prompt=getattr(task, "feedback_prompt", ""),
    )


def owner_context_for_task(
    application: object,
    task: object,
) -> tuple[Any | None, Any | None]:
    """Recover the owner's normal session/execution without widening scope."""

    root_event = owner_event_for_task(application, task)
    if root_event is None:
        return None, None
    return root_event.session, root_event.execution


def owner_event_for_task(application: object, task: object) -> object | None:
    runtime_state = getattr(application, "runtime_state", None)
    repository = getattr(runtime_state, "run_repository", None)
    getter = getattr(repository, "get", None)
    if not callable(getter):
        return None
    try:
        record = getter(getattr(task, "owner_run_id"))
        root_event = getattr(record, "root_event", None)
        if root_event is None:
            return None
        return root_event
    except Exception:
        return None


__all__ = [
    "deliver_workbench_feedback",
    "feedback_from_task",
    "has_pending_workbench_feedback",
    "owner_context_for_task",
    "WorkbenchFeedbackDelivery",
    "WorkbenchPostAckRelease",
]
