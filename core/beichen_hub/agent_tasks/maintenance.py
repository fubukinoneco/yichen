"""Owner-side timeout and feedback delivery for local Beichen agent tasks.

This is deliberately an event source, not a second scheduler: it has one
small responsibility only.  It turns already-due local waits into terminal
records and retries their already-reserved feedback events through the normal
Hub ingress.  It also retries accepted Workbench feedback's owner-thread
release from local durable state; it never polls or cancels a Workbench task.
"""

from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol

from ..contracts import (
    ExecutionContext,
    HubRunState,
    InboundEvent,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    RunId,
    SessionContext,
    SubmissionResult,
    utc_now,
)
from .contracts import AgentTask, AgentTaskStatus
from .event_factory import (
    AgentTaskFeedback,
    AgentTaskFeedbackStatus,
    build_agent_task_feedback_event,
)
from .repository import PostAckReleaseScanCursor
from .service import AgentTaskService


class AgentTaskMaintenanceRecorder(Protocol):
    def record_process_event(self, payload: dict[str, Any]) -> None:
        ...

    def record_error(
        self,
        *,
        name: str,
        source_component: str,
        payload: Any,
    ) -> None:
        ...


class AgentTaskOwnerContextProvider(Protocol):
    """Read the original owner-run scheduling context for local feedback."""

    def __call__(
        self,
        run_id: RunId,
    ) -> tuple[SessionContext, ExecutionContext | None]:
        ...


class AgentTaskFeedbackSubmitter(Protocol):
    def __call__(
        self,
        event: InboundEvent,
        *,
        continuation_source_run_id: RunId | None = None,
    ) -> SubmissionResult:
        ...


@dataclass(frozen=True, slots=True)
class AgentTaskMaintenanceConfig:
    enabled: bool = True
    poll_interval_seconds: float = 60.0
    batch_size: int = 128

    def __post_init__(self) -> None:
        if self.poll_interval_seconds <= 0:
            raise ValueError("agent task maintenance interval must be positive")
        if isinstance(self.batch_size, bool) or self.batch_size < 1:
            raise ValueError("agent task maintenance batch size must be positive")


class AgentTaskMaintenance:
    """Maintain local feedback delivery and its owner-thread release cleanup.

    ``AgentTaskService`` owns all durable transitions.  This class only calls
    its narrow timeout/pending-feedback operations and submits the resulting
    standard events through the existing Hub path.
    """

    component_name = "agent_task_maintenance"

    def __init__(
        self,
        service: AgentTaskService,
        *,
        config: AgentTaskMaintenanceConfig | None = None,
        recorder: AgentTaskMaintenanceRecorder | None = None,
        owner_context_provider: AgentTaskOwnerContextProvider | None = None,
        owner_release_retry: Callable[[RunId], Any] | None = None,
        deferred_release_retry: Callable[[LogicalWorkThreadRef], Any | None]
        | None = None,
    ) -> None:
        self.config = config or AgentTaskMaintenanceConfig()
        self._service = service
        self._recorder = recorder
        self._owner_context_provider = owner_context_provider
        self._owner_release_retry = owner_release_retry
        self._deferred_release_retry = deferred_release_retry
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._submit_event: AgentTaskFeedbackSubmitter | None = None
        self._checks = 0
        self._last_result: dict[str, Any] | None = None
        self._last_error_code: str | None = None
        self._result_observer: Callable[[bool, Mapping[str, Any]], None] | None = None
        self._post_ack_release_cursor: PostAckReleaseScanCursor | None = None
        self._post_ack_release_failures: dict[str, str] = {}

    def bind_result_observer(
        self,
        observer: Callable[[bool, Mapping[str, Any]], None] | None,
    ) -> None:
        self._result_observer = observer

    def start(
        self,
        *,
        submit_event: AgentTaskFeedbackSubmitter,
        get_run: Callable[[RunId], HubRunState],
    ) -> None:
        del get_run
        with self._lock:
            self._submit_event = submit_event
            if not self.config.enabled:
                return
            if self._thread is not None and self._thread.is_alive():
                return
            self._stop = threading.Event()
        # Startup must recover already-due waits and previously reserved
        # feedback before the normal interval begins. A transient first-pass
        # failure is already diagnosed by run_once and must not kill the
        # lifecycle retry loop that can recover it on the next tick.
        try:
            self.run_once(submit_event=submit_event)
        except Exception:
            pass
        with self._lock:
            if self._stop.is_set():
                return
            self._thread = threading.Thread(
                target=self._loop,
                args=(self._stop,),
                name="beichen-agent-task-maintenance",
                daemon=True,
            )
            self._thread.start()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
        if thread is not None:
            thread.join(
                timeout=max(1.0, min(self.config.poll_interval_seconds, 5.0))
            )
        with self._lock:
            if thread is None or not thread.is_alive():
                self._thread = None

    def run_once(
        self,
        *,
        now: datetime | None = None,
        submit_event: AgentTaskFeedbackSubmitter | None = None,
    ) -> dict[str, Any]:
        """Expire due waits and submit only pending local feedback events."""

        current = utc_now() if now is None else now
        with self._lock:
            self._checks += 1
            active_submitter = submit_event or self._submit_event
        if not self.config.enabled:
            result = {
                "status": "disabled",
                "checked_at": current.isoformat(),
                "timed_out": 0,
                "feedback_submitted": 0,
                "feedback_pending": 0,
                "feedback_failed": 0,
                "post_ack_release_checked": 0,
                "post_ack_release_released": 0,
                "post_ack_release_pending": 0,
                "post_ack_release_failed": 0,
            }
            self._set_result(result)
            return result
        try:
            release_result = self._retry_post_ack_releases()
            if active_submitter is None:
                result = {
                    "status": (
                        "awaiting_runtime"
                        if release_result["failed"] == 0
                        else "degraded"
                    ),
                    "checked_at": current.isoformat(),
                    "timed_out": 0,
                    "feedback_submitted": 0,
                    "feedback_pending": 0,
                    "feedback_failed": 0,
                    "post_ack_release_checked": release_result["checked"],
                    "post_ack_release_released": release_result["released"],
                    "post_ack_release_pending": release_result["pending"],
                    "post_ack_release_failed": release_result["failed"],
                }
                self._set_result(result)
                self._notify_result(release_result["failed"] == 0, result)
                return result
            timed_out = self._service.claim_due_tasks(
                now=current,
                limit=self.config.batch_size,
            )
            pending = self._service.list_pending_feedback(
                limit=self.config.batch_size,
                # Workbench delivery requires the Desktop's restricted host
                # authority, installed by its shared delivery consumer.
                exclude_workbench=True,
            )
            submitted = 0
            failed = 0
            skipped = 0
            for task in pending:
                outcome = self._submit_pending_feedback(
                    task,
                    submit_event=active_submitter,
                    now=current,
                )
                if outcome == "submitted":
                    submitted += 1
                elif outcome == "skipped":
                    skipped += 1
                else:
                    failed += 1
            result = {
                "status": (
                    "healthy"
                    if failed == 0 and release_result["failed"] == 0
                    else "degraded"
                ),
                "checked_at": current.isoformat(),
                "timed_out": len(timed_out),
                "feedback_submitted": submitted,
                "feedback_pending": len(pending) - submitted - skipped,
                "feedback_failed": failed,
                "feedback_skipped": skipped,
                "post_ack_release_checked": release_result["checked"],
                "post_ack_release_released": release_result["released"],
                "post_ack_release_pending": release_result["pending"],
                "post_ack_release_failed": release_result["failed"],
            }
            self._set_result(result)
            if timed_out or submitted or failed or release_result["released"]:
                self._record("agent_tasks.maintenance", result)
            self._notify_result(
                failed == 0 and release_result["failed"] == 0,
                result,
            )
            return result
        except Exception as exc:
            result = {
                "status": "failed",
                "checked_at": current.isoformat(),
                "error_code": getattr(exc, "code", type(exc).__name__),
            }
            self._set_result(result)
            self._record_error("run_once", exc)
            self._notify_result(False, result)
            raise

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": (
                    "running"
                    if thread is not None and thread.is_alive()
                    else "disabled"
                    if not self.config.enabled
                    else "stopped"
                ),
                "thread_alive": bool(thread and thread.is_alive()),
                "poll_interval_seconds": self.config.poll_interval_seconds,
                "batch_size": self.config.batch_size,
                "checks": self._checks,
                "last_result": self._last_result,
                "last_error_code": self._last_error_code,
            }

    def _loop(self, stop_event: threading.Event) -> None:
        while not stop_event.wait(self.config.poll_interval_seconds):
            try:
                self.run_once()
            except Exception:
                # The durable pending-feedback record is retried on the next
                # owner tick; no independent retry scheduler is introduced.
                continue

    def _submit_pending_feedback(
        self,
        task: AgentTask,
        *,
        submit_event: AgentTaskFeedbackSubmitter,
        now: datetime,
    ) -> str:
        if task.status not in {
            AgentTaskStatus.SUCCEEDED,
            AgentTaskStatus.FAILED,
            AgentTaskStatus.TIMED_OUT,
            AgentTaskStatus.CANCELLED,
        }:
            return "skipped"
        if task.feedback_event_id is None:
            return "skipped"
        feedback_status = (
            AgentTaskFeedbackStatus(task.terminal_disposition)
            if task.terminal_disposition is not None
            else AgentTaskFeedbackStatus.TIMED_OUT
            if task.status is AgentTaskStatus.TIMED_OUT
            else AgentTaskFeedbackStatus.COMPLETED
            if task.status is AgentTaskStatus.SUCCEEDED
            else AgentTaskFeedbackStatus.FAILED
        )
        feedback = AgentTaskFeedback(
            task_id=task.task_id,
            task_name=task.task_name,
            task_summary=task.task_summary,
            status=feedback_status,
            result_summary=task.result_summary,
            failure_summary=task.failure_summary,
            business_target_ref=task.business_target_ref,
            occurred_at=task.finished_at or now,
            feedback_event_id=task.feedback_event_id,
        )
        session: SessionContext | None = None
        execution: ExecutionContext | None = None
        if self._owner_context_provider is not None:
            try:
                session, execution = self._owner_context_provider(task.owner_run_id)
            except Exception:
                # A purged or otherwise unavailable owner run must not strand
                # durable feedback.  The event factory uses its local TASK
                # session fallback only in this recovery case.
                pass
        try:
            submitted = submit_event(
                build_agent_task_feedback_event(
                    feedback,
                    session=session,
                    execution=execution,
                ),
                continuation_source_run_id=(
                    task.owner_run_id if task.logical_work_thread_ref is not None else None
                ),
            )
            if not (submitted.accepted or submitted.duplicate):
                return "failed"
            self._service.acknowledge_feedback(
                task.task_id,
                feedback_event_id=task.feedback_event_id,
                accepted_at=now,
            )
            return "submitted"
        except Exception as exc:
            self._record_error(
                "feedback_submit",
                exc,
                task_id=task.task_id,
            )
            return "failed"

    def _retry_post_ack_releases(self) -> dict[str, int]:
        result = {"checked": 0, "released": 0, "pending": 0, "failed": 0}
        retry = self._owner_release_retry
        deferred_retry = self._deferred_release_retry
        load_candidate_page = getattr(
            self._service,
            "post_ack_release_candidate_page",
            None,
        )
        if (retry is None and deferred_retry is None) or not callable(
            load_candidate_page
        ):
            return result
        with self._lock:
            cursor = self._post_ack_release_cursor
        page = load_candidate_page(
            limit=self.config.batch_size,
            after=cursor,
        )
        candidates = page.candidates
        with self._lock:
            self._post_ack_release_cursor = page.next_cursor
        handled_refs: set[tuple[str, int]] = set()
        if deferred_retry is not None:
            for ref in page.inspected_thread_refs:
                ref_key = (ref.thread_id, ref.generation)
                try:
                    thread = deferred_retry(ref)
                except Exception as exc:
                    result["checked"] += 1
                    result["failed"] += 1
                    handled_refs.add(ref_key)
                    code = str(
                        getattr(
                            exc,
                            "code",
                            "beichen.logical_work_thread_release_recovery_failed",
                        )
                    )
                    failure_key = f"{ref.thread_id}:{ref.generation}"
                    with self._lock:
                        previous = self._post_ack_release_failures.get(failure_key)
                        self._post_ack_release_failures[failure_key] = code
                        self._bound_release_failure_tracking()
                    if previous != code:
                        self._record(
                            "logical_work_threads.release_recovery_failed",
                            {
                                **ref.model_dump(mode="json"),
                                "error_code": code,
                            },
                        )
                    continue
                if thread is None:
                    continue
                result["checked"] += 1
                handled_refs.add(ref_key)
                status = getattr(getattr(thread, "status", None), "value", None)
                if status == LogicalWorkThreadStatus.RELEASED.value:
                    result["released"] += 1
                    failure_key = f"{ref.thread_id}:{ref.generation}"
                    with self._lock:
                        previous = self._post_ack_release_failures.pop(
                            failure_key,
                            None,
                        )
                    if previous is not None:
                        self._record(
                            "logical_work_threads.release_recovery_recovered",
                            ref.model_dump(mode="json"),
                        )
                else:
                    result["pending"] += 1
        for task in candidates:
            task_ref = getattr(task, "logical_work_thread_ref", None)
            if task_ref is not None and (
                task_ref.thread_id,
                task_ref.generation,
            ) in handled_refs:
                continue
            if retry is None:
                continue
            result["checked"] += 1
            task_id = str(getattr(task, "task_id"))
            owner_run_id = str(getattr(task, "owner_run_id"))
            try:
                thread = retry(owner_run_id)
            except Exception as exc:
                result["failed"] += 1
                code = str(
                    getattr(exc, "code", "beichen.workbench_post_ack_release_failed")
                )
                with self._lock:
                    previous = self._post_ack_release_failures.get(task_id)
                    self._post_ack_release_failures[task_id] = code
                    self._bound_release_failure_tracking()
                if previous != code:
                    self._record(
                        "agent_tasks.post_ack_release_failed",
                        {
                            "task_id": task_id,
                            "owner_run_id": owner_run_id,
                            "error_code": code,
                        },
                    )
                continue
            status = getattr(getattr(thread, "status", None), "value", None)
            if status == LogicalWorkThreadStatus.RELEASED.value:
                result["released"] += 1
                with self._lock:
                    previous = self._post_ack_release_failures.pop(task_id, None)
                if previous is not None:
                    self._record(
                        "agent_tasks.post_ack_release_recovered",
                        {
                            "task_id": task_id,
                            "owner_run_id": owner_run_id,
                        },
                    )
            else:
                result["pending"] += 1
        return result

    def _bound_release_failure_tracking(self) -> None:
        tracking_limit = max(self.config.batch_size * 4, 128)
        while len(self._post_ack_release_failures) > tracking_limit:
            oldest_key = next(iter(self._post_ack_release_failures))
            self._post_ack_release_failures.pop(oldest_key, None)

    def _set_result(self, result: Mapping[str, Any]) -> None:
        with self._lock:
            self._last_result = dict(result)
            self._last_error_code = (
                str(result["error_code"])
                if result.get("error_code") is not None
                else None
            )

    def _record(self, event: str, payload: Mapping[str, Any]) -> None:
        if self._recorder is None:
            return
        try:
            self._recorder.record_process_event(
                {
                    "event": event,
                    "component": self.component_name,
                    **dict(payload),
                }
            )
        except Exception:
            pass

    def _record_error(
        self,
        name: str,
        error: Exception,
        *,
        task_id: str | None = None,
    ) -> None:
        if self._recorder is None:
            return
        payload: dict[str, Any] = {"exception_type": type(error).__name__}
        if task_id is not None:
            payload["task_id"] = task_id
        try:
            self._recorder.record_error(
                name=name,
                source_component=self.component_name,
                payload=payload,
            )
        except Exception:
            pass

    def _notify_result(self, success: bool, result: Mapping[str, Any]) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass


__all__ = [
    "AgentTaskMaintenance",
    "AgentTaskMaintenanceConfig",
    "AgentTaskOwnerContextProvider",
    "AgentTaskMaintenanceRecorder",
]
