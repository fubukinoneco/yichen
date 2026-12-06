from __future__ import annotations

from datetime import datetime, timedelta, timezone

from ..contracts.common import RunId, ensure_utc, utc_now
from ..contracts.work_thread import LogicalWorkThreadRef
from .contracts import (
    DEFAULT_AGENT_TASK_WAIT_SECONDS,
    AgentTask,
    AgentTaskDeadlineChange,
)
from .repository import (
    AgentTaskChildWorkPort,
    PostAckReleaseCandidatePage,
    PostAckReleaseScanCursor,
    SQLiteAgentTaskRepository,
)


DEFAULT_AGENT_TASK_TIMEOUT_SUMMARY = "Agent task wait deadline expired."


class AgentTaskService:
    """Small domain facade for Beichen-owned asynchronous task waits.

    The service never talks to Workbench.  The optional child-work port only
    updates M01's existing local release blocker in the same SQLite transaction
    as each task mutation.
    """

    def __init__(
        self,
        repository: SQLiteAgentTaskRepository,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> None:
        self.repository = repository
        self._child_work = child_work

    def create_waiting_task(
        self,
        *,
        owner_run_id: RunId,
        task_name: str,
        task_summary: str,
        feedback_correlation: str | None = None,
        task_id: str | None = None,
        logical_work_thread_ref: LogicalWorkThreadRef | None = None,
        wait_seconds: int | None = DEFAULT_AGENT_TASK_WAIT_SECONDS,
        business_target_ref: str | None = None,
        related_to_hint: str = "",
        feedback_prompt: str = "",
        task_kind: str = "local_wait",
        now: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        checked_now = ensure_utc(now or utc_now())
        deadline = (
            datetime.max.replace(tzinfo=timezone.utc)
            if wait_seconds is None
            else _deadline_after(checked_now, wait_seconds)
        )
        local_task_id = task_id or self._new_task_id()
        task = AgentTask(
            task_id=local_task_id,
            task_name=task_name,
            task_summary=task_summary,
            owner_run_id=owner_run_id,
            logical_work_thread_ref=logical_work_thread_ref,
            business_target_ref=business_target_ref,
            related_to_hint=related_to_hint,
            feedback_prompt=feedback_prompt,
            task_kind=task_kind,
            feedback_correlation=feedback_correlation or local_task_id,
            created_at=checked_now,
            deadline_at=deadline,
            deadline_updated_at=checked_now,
        )
        return self.repository.create(
            task,
            child_work=self._resolve_child_work(child_work),
        )

    def get_task(self, task_id_or_correlation: str) -> AgentTask | None:
        return self.repository.resolve(task_id_or_correlation)

    def list_waiting_tasks(self, *, limit: int = 128) -> tuple[AgentTask, ...]:
        return self.repository.list_waiting(limit=limit)

    def claim_due_tasks(
        self,
        *,
        now: datetime | None = None,
        limit: int = 128,
    ) -> tuple[AgentTask, ...]:
        return self.repository.claim_due(
            now=now,
            limit=limit,
            child_work=self._child_work,
            failure_summary=DEFAULT_AGENT_TASK_TIMEOUT_SUMMARY,
        )

    def list_pending_feedback(
        self,
        *,
        limit: int = 128,
        exclude_workbench: bool = False,
    ) -> tuple[AgentTask, ...]:
        return self.repository.pending_feedback(limit=limit, exclude_workbench=exclude_workbench)

    def post_ack_release_candidate_page(
        self,
        *,
        limit: int = 128,
        after: PostAckReleaseScanCursor | None = None,
    ) -> PostAckReleaseCandidatePage:
        return self.repository.post_ack_release_candidate_page(
            limit=limit,
            after=after,
        )

    def cancel_task(
        self,
        task_id_or_correlation: str,
        *,
        reason: str | None = None,
        finished_at: datetime | None = None,
    ) -> AgentTask:
        return self.repository.cancel(
            task_id_or_correlation,
            reason=_optional_text(reason),
            finished_at=finished_at,
            child_work=self._child_work,
        )

    def mark_submission_failed(
        self,
        task_id_or_correlation: str,
        *,
        failure_summary: str,
        finished_at: datetime | None = None,
    ) -> AgentTask:
        return self.repository.mark_submission_failed(
            task_id_or_correlation,
            failure_summary=failure_summary,
            finished_at=finished_at,
            child_work=self._child_work,
        )

    def settle_external_feedback(
        self,
        task_id_or_correlation: str,
        *,
        success: bool,
        result_summary: str | None = None,
        failure_summary: str | None = None,
        finished_at: datetime | None = None,
    ) -> AgentTask:
        if not isinstance(success, bool):
            raise ValueError("success must be a boolean")
        return self.repository.settle_external_feedback(
            task_id_or_correlation,
            success=success,
            result_summary=result_summary,
            failure_summary=failure_summary,
            finished_at=finished_at,
            child_work=self._child_work,
        )

    def settle_workbench_terminal(
        self,
        task_id: str,
        *,
        terminal_disposition: str,
        result_summary: str | None = None,
        failure_summary: str | None = None,
        business_target_ref: str | None = None,
        finished_at: datetime | None = None,
    ) -> AgentTask:
        return self.repository.settle_workbench_terminal(
            task_id,
            terminal_disposition=terminal_disposition,
            result_summary=result_summary,
            failure_summary=failure_summary,
            business_target_ref=business_target_ref,
            finished_at=finished_at,
            child_work=self._child_work,
        )

    def set_wait(
        self,
        task_id_or_correlation: str,
        *,
        seconds: int,
        now: datetime | None = None,
    ) -> AgentTaskDeadlineChange:
        checked_now = ensure_utc(now or utc_now())
        return self.repository.replace_deadline(
            task_id_or_correlation,
            deadline_at=_deadline_after(checked_now, seconds),
            updated_at=checked_now,
        )

    def extend_wait(
        self,
        task_id_or_correlation: str,
        *,
        seconds: int,
        now: datetime | None = None,
    ) -> AgentTaskDeadlineChange:
        checked_now = ensure_utc(now or utc_now())
        extra = _positive_seconds(seconds)
        # The repository reads the current deadline in the same transaction
        # as its update so concurrent extensions cannot overwrite one another.
        return self.repository.extend_deadline(
            task_id_or_correlation,
            seconds=extra,
            updated_at=checked_now,
        )

    def acknowledge_feedback(
        self,
        task_id_or_correlation: str,
        *,
        feedback_event_id: str,
        accepted_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        return self.repository.acknowledge_feedback(
            task_id_or_correlation,
            feedback_event_id=feedback_event_id,
            accepted_at=accepted_at,
            child_work=self._resolve_child_work(child_work),
        )

    def _resolve_child_work(
        self,
        child_work: AgentTaskChildWorkPort | None,
    ) -> AgentTaskChildWorkPort | None:
        return self._child_work if child_work is None else child_work

    @staticmethod
    def _new_task_id() -> str:
        from .contracts import new_agent_task_id

        return new_agent_task_id()


def _positive_seconds(seconds: int) -> int:
    if isinstance(seconds, bool) or not isinstance(seconds, int) or seconds <= 0:
        raise ValueError("wait seconds must be a positive integer")
    try:
        timedelta(seconds=seconds)
    except OverflowError as error:
        raise ValueError("wait seconds exceed the supported datetime range") from error
    return seconds


def _deadline_after(start: datetime, seconds: int) -> datetime:
    checked_seconds = _positive_seconds(seconds)
    try:
        return start + timedelta(seconds=checked_seconds)
    except OverflowError as error:
        raise ValueError("wait deadline exceeds the supported datetime range") from error


def _optional_text(value: str | None) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise ValueError("task text must be a string")
    return value.strip() or None


__all__ = [
    "DEFAULT_AGENT_TASK_TIMEOUT_SUMMARY",
    "AgentTaskService",
]
