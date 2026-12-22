from __future__ import annotations

import json
import logging
import threading
from collections.abc import Callable, Iterator, Mapping
from datetime import datetime, timedelta
from typing import Any, Protocol

from core.automation.free_plan_script_port import FreePlanScriptRequest

from ..automation_event_policy import is_registered_automation_trigger_event
from ..contracts import (
    ExecutionContext,
    HubRunState,
    InboundEvent,
    ScheduleExecutionMode,
    ScheduleOccurrence,
    ScheduledTask,
    SubmissionResult,
    utc_now,
)
from ..contracts.run import TERMINAL_STATUSES
from ..errors import HUB_SCHEDULE_CONFLICT, HUB_SCHEDULER_NOT_RUNNING, HubRuntimeError
from ..run_repository import RunRecord
from .config import SchedulerConfig, SchedulerConfigStore
from .event_factory import (
    event_for_occurrence,
    notification_event_for_occurrence,
)
from .repository import SQLiteScheduleRepository


_LOGGER = logging.getLogger(__name__)


class SchedulerRecorder(Protocol):
    def record_process_event(self, payload: dict[str, Any]) -> None: ...

    def record_error(
        self,
        *,
        name: str,
        source_component: str,
        payload: Any,
    ) -> None: ...


class FreePlanScriptRunner(Protocol):
    def execute(self, request: FreePlanScriptRequest) -> Any: ...

    def reconcile(self, request: FreePlanScriptRequest) -> Any: ...


class ScheduleEventSource:
    component_name = "schedule_event_source"

    def __init__(
        self,
        repository: SQLiteScheduleRepository,
        *,
        config: SchedulerConfig | None = None,
        config_dir: str | None = None,
        recorder: SchedulerRecorder | None = None,
        script_runner: FreePlanScriptRunner | None = None,
        find_run_by_deduplication_key: Callable[[str], RunRecord | None] | None = None,
        registered_wakeup_is_current: Callable[[ScheduledTask], bool] | None = None,
        registered_wakeup_ready: Callable[[], bool] | None = None,
        execution_context_provider: (
            Callable[[ScheduledTask], ExecutionContext] | None
        ) = None,
    ) -> None:
        self.config = config or SchedulerConfigStore(config_dir).load()
        self._repository = repository
        self._recorder = recorder
        self._script_runner = script_runner
        self._find_run_by_deduplication_key = find_run_by_deduplication_key
        self._registered_wakeup_is_current = registered_wakeup_is_current
        self._registered_wakeup_ready = registered_wakeup_ready
        self._execution_context_provider = execution_context_provider
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._restart_watcher: threading.Thread | None = None
        self._pending_start: tuple[
            Callable[[InboundEvent], SubmissionResult],
            Callable[[str], HubRunState],
            FreePlanScriptRunner | None,
            Callable[[ScheduledTask], ExecutionContext] | None,
        ] | None = None
        self._submit: Callable[[InboundEvent], SubmissionResult] | None = None
        self._get_run: Callable[[str], HubRunState] | None = None
        self._result_observer: Callable[[bool, Mapping[str, Any]], None] | None = None
        self._last_error: str | None = None
        self._submitted = 0
        self._coalesced = 0
        self._started_at: datetime | None = None
        self._due_cursor: tuple[int, str, str] | None = None
        self._startup_reconciled = False

    def bind_result_observer(
        self,
        observer: Callable[[bool, Mapping[str, Any]], None] | None,
    ) -> None:
        """Attach a best-effort observer for real scheduler ticks.

        The observer is a reporting hook only.  Its exceptions are swallowed
        so a health projection cannot stop the scheduler owner.
        """
        with self._lock:
            self._result_observer = observer

    def start(
        self,
        *,
        submit_event: Callable[[InboundEvent], SubmissionResult],
        get_run: Callable[[str], HubRunState],
        script_runner: FreePlanScriptRunner | None = None,
        execution_context_provider: (
            Callable[[ScheduledTask], ExecutionContext] | None
        ) = None,
    ) -> None:
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                if self._stop.is_set():
                    # ``stop`` has a bounded join because a script runner or
                    # submitter may be blocking.  Queue this restart behind
                    # that worker instead of creating two scheduler loops.
                    self._pending_start = (
                        submit_event,
                        get_run,
                        script_runner,
                        execution_context_provider,
                    )
                    watcher = self._restart_watcher
                    if watcher is None or not watcher.is_alive():
                        watcher = threading.Thread(
                            target=self._restart_after_stop,
                            args=(self._thread,),
                            name="beichen-scheduler-restart",
                            daemon=True,
                        )
                        self._restart_watcher = watcher
                        watcher.start()
                return
            self._submit = submit_event
            self._get_run = get_run
            if script_runner is not None:
                self._script_runner = script_runner
            if execution_context_provider is not None:
                self._execution_context_provider = execution_context_provider
            self._stop = threading.Event()
            self._started_at = utc_now()
            self._due_cursor = None
            self._startup_reconciled = False
            self._thread = threading.Thread(
                target=self._loop,
                name="beichen-scheduler",
                daemon=True,
            )
            self._thread.start()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
            self._pending_start = None
        if thread is not None:
            thread.join(timeout=max(1.0, self.config.poll_seconds * 4))
        with self._lock:
            self._submit = None
            self._get_run = None
            # Do not allow a new worker while a blocked script or submitter is
            # still unwinding.  The old worker observes the stop event and
            # will be replaced by the next start call after it exits.
            if thread is None or not thread.is_alive():
                self._thread = None

    def _restart_after_stop(self, old_thread: threading.Thread) -> None:
        old_thread.join()
        with self._lock:
            if self._thread is not old_thread:
                return
            pending = self._pending_start
            self._pending_start = None
            self._restart_watcher = None
            self._thread = None
        if pending is not None:
            self.start(
                submit_event=pending[0],
                get_run=pending[1],
                script_runner=pending[2],
                execution_context_provider=pending[3],
            )

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": (
                    "healthy"
                    if thread is not None
                    and thread.is_alive()
                    and self._last_error is None
                    else "stopped"
                    if thread is None
                    else "degraded"
                ),
                "thread_alive": bool(thread and thread.is_alive()),
                "submitted": self._submitted,
                "coalesced": self._coalesced,
                "last_error": self._last_error,
            }

    def _loop(self) -> None:
        while not self._stop.wait(self.config.poll_seconds):
            try:
                self._tick()
                with self._lock:
                    self._last_error = None
                self._notify_result(
                    True,
                    {
                        "event": "schedule.tick",
                        "status": "succeeded",
                    },
                )
            except Exception as exc:
                with self._lock:
                    self._last_error = type(exc).__name__
                self._notify_result(
                    False,
                    {
                        "event": "schedule.tick",
                        "status": "failed",
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    },
                )
                self._record_error(
                    "scheduler.tick_failed",
                    {
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    },
                )

    def _tick(self) -> None:
        get_run = self._get_run
        if get_run is None or self._submit is None:
            raise HubRuntimeError(
                HUB_SCHEDULER_NOT_RUNNING,
                "The scheduler runtime callbacks are not bound.",
            )
        if not self._startup_reconciled:
            self._skip_startup_missed()
            self._startup_reconciled = True
        self._recover_claimed()
        self._reconcile(get_run)
        self._notify_pending()
        now = utc_now()
        for task, active in self._due_work(now, get_run):
            occurrence: ScheduleOccurrence | None
            if task.pending_coalesced:
                if active:
                    if task.next_fire_at <= now:
                        occurrence = self._repository.skip_due(task.schedule_id, now)
                        if occurrence is not None:
                            self._coalesced += 1
                            self._record_occurrence("schedule.skipped", task, occurrence)
                    continue
                occurrence = self._repository.claim_coalesced(task.schedule_id)
                if occurrence is not None:
                    self._record_occurrence("schedule.coalesced_released", task, occurrence)
            elif active:
                if task.make_up:
                    occurrence = self._repository.coalesce_due(task.schedule_id, now)
                    if occurrence is not None:
                        self._coalesced += 1
                        self._record_occurrence("schedule.coalesced", task, occurrence)
                else:
                    occurrence = self._repository.skip_due(task.schedule_id, now)
                    if occurrence is not None:
                        self._record_occurrence("schedule.skipped", task, occurrence)
                continue
            else:
                occurrence = self._repository.claim_due(task.schedule_id, now)
            if occurrence is not None:
                # The due-list snapshot may predate a concurrent definition
                # update.  The claim is the transactional freeze point; read
                # that frozen definition once more before execution.
                frozen_task = self._repository.get(occurrence.schedule_id)
                self._execute_occurrence(frozen_task, occurrence)

    def _due_work(
        self, now: datetime, get_run: Callable[[str], HubRunState],
    ) -> Iterator[tuple[ScheduledTask, bool]]:
        # Readiness lives in the decoded plan and the live runtime. Bound the
        # scan separately from the work quota, resuming after a blocked prefix.
        budget = self.config.due_batch_size
        seen: set[str] = set()
        for page in range(4):
            rows = self._repository.list_due(now, limit=self.config.due_batch_size, after=self._due_cursor)
            if not rows:
                wrap = page == 0 and self._due_cursor is not None
                self._due_cursor = None
                if wrap:
                    continue
                return
            for task in rows:
                self._due_cursor = (int(task.pending_coalesced), task.next_fire_at.isoformat(), task.schedule_id)
                if task.schedule_id in seen:
                    continue
                seen.add(task.schedule_id)
                if not self._ready_for_registered_wakeup(task):
                    continue
                active = self._run_active(task, get_run)
                if task.pending_coalesced and active and task.next_fire_at > now:
                    continue
                yield task, active
                budget -= 1
                if not budget:
                    return
            if len(rows) < self.config.due_batch_size:
                self._due_cursor = None
                return

    def _skip_startup_missed(self) -> None:
        """Skip persisted no-make-up work that was already late at start.

        A task created after the worker starts remains ordinary live work.  A
        task that was already persisted and overdue before that boundary is
        advanced without creating a synthetic execution.  The repository
        performs the final in-flight occurrence guard transactionally.
        """
        cutoff = self._started_at
        if cutoff is None:
            return
        for task in self._repository.list_startup_due(cutoff):
            if (
                task.make_up
                or task.created_at > cutoff
                or task.next_fire_at >= cutoff
            ):
                continue
            occurrence = self._repository.skip_missed_before(
                task.schedule_id,
                cutoff=cutoff,
                now=utc_now(),
            )
            if occurrence is not None:
                self._record_occurrence(
                    "schedule.startup_missed",
                    task,
                    occurrence,
                )

    def _recover_claimed(self) -> None:
        """Recover claims whose submission result was not persisted.

        A claim is already-started work.  Cancelling or deleting the plan only
        stops future claims, so recovery must still submit or reconcile this
        occurrence through its stable identity.
        """
        for occurrence in self._repository.list_claimed():
            try:
                task = self._repository.get(occurrence.schedule_id)
            except Exception:
                continue
            self._execute_occurrence(task, occurrence)

    def _execute_occurrence(
        self,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
    ) -> None:
        if task.execution_mode == ScheduleExecutionMode.AUTOMATION_SCRIPT:
            self._execute_script_occurrence(task, occurrence)
        else:
            self._submit_occurrence(task, occurrence)

    def _submit_occurrence(
        self,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
    ) -> None:
        submit = self._submit
        if submit is None:
            raise HubRuntimeError(
                HUB_SCHEDULER_NOT_RUNNING,
                "The scheduler cannot submit events.",
            )
        event = event_for_occurrence(
            task,
            occurrence,
            execution=self._execution_for(task),
        )
        admitted = self._find_admitted_run(event)
        duplicate = admitted is not None
        if admitted is not None:
            run_id = admitted.state.run_id
        else:
            if not self._ready_for_registered_wakeup(task):
                return  # Keep an existing claim on its original occurrence until the host is ready.
            if task.registered_authority is not None and (
                self._registered_wakeup_is_current is None
                or self._registered_wakeup_is_current(task) is not True
            ):
                failed = self._repository.mark_submission_failed(
                    occurrence, "Could not verify the registered identity and permission; no Run was submitted.",
                )
                self._record_occurrence("schedule.registered_authority_denied", task, failed)
                return
            try:
                result = submit(event)
            except Exception as exc:
                # Submission can raise after the Run is already durable.
                # Without an authoritative read, keep the original claim.
                admitted = self._find_admitted_run(event)
                if admitted is None:
                    if self._find_run_by_deduplication_key is not None:
                        self._repository.mark_submission_failed(
                            occurrence, f"{type(exc).__name__}: {exc}"
                        )
                    raise
                run_id = admitted.state.run_id
                duplicate = True
                self._record_error(
                    "scheduler.submission_reconciled",
                    {
                        "occurrence_key": occurrence.occurrence_key,
                        "run_id": run_id,
                        "exception_type": type(exc).__name__,
                    },
                )
            else:
                run_id = result.run_id
                duplicate = result.duplicate
        # If this commit fails, recovery reads the exact original admission.
        self._repository.mark_submitted(
            occurrence, trigger_event_id=event.event_id, run_id=run_id
        )
        self._submitted += 1
        self._record_process_event(
            {
                "event": "schedule.submitted",
                "schedule_id": task.schedule_id,
                "occurrence_key": occurrence.occurrence_key,
                "run_id": run_id,
                "duplicate": duplicate,
            }
        )

    def _ready_for_registered_wakeup(self, task: ScheduledTask) -> bool:
        return (task.registered_authority is None or self._registered_wakeup_ready is None
                or self._registered_wakeup_ready() is True)

    def _find_admitted_run(self, event: InboundEvent) -> RunRecord | None:
        find_run = self._find_run_by_deduplication_key
        if find_run is None:
            return None
        record = find_run(event.deduplication_key)
        if record is not None and (
            record.root_event.event_id != event.event_id
            or (is_registered_automation_trigger_event(event) and (
                record.root_event.source != event.source
                or record.root_event.payload != event.payload
                or record.root_event.session != event.session
            ))
        ):
            raise HubRuntimeError(
                HUB_SCHEDULE_CONFLICT,
                "The occurrence identity does not match the stored Run.",
            )
        return record

    def _execute_script_occurrence(
        self,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
    ) -> None:
        runner = self._script_runner
        base_receipt = {
            "receipt_type": "free_plan_script_operation",
            "status": "started",
            "schedule_id": task.schedule_id,
            "plan_revision": occurrence.plan_revision,
            "occurrence_key": occurrence.occurrence_key,
            "script_sha256": occurrence.script_sha256,
        }
        receipt_status = _receipt_status(occurrence.receipt)
        if receipt_status == "effect_unknown":
            self._mark_script_effect_unknown(
                task,
                occurrence,
                base_receipt=base_receipt,
                reason_code="script_effect_unknown_after_restart",
            )
            return
        if runner is None:
            if receipt_status == "started":
                self._mark_script_effect_unknown(
                    task,
                    occurrence,
                    base_receipt=base_receipt,
                    reason_code="script_reconciliation_unavailable",
                )
            else:
                self._repository.mark_script_finished(
                    occurrence.occurrence_key,
                    succeeded=False,
                    summary="free_plan_script_runner_unavailable",
                    receipt={
                        **base_receipt,
                        "status": "failed",
                        "reason_code": "runner_unavailable",
                    },
                )
            return
        if task.script_sha256 is None or task.script is None:
            if receipt_status == "started":
                self._mark_script_effect_unknown(
                    task,
                    occurrence,
                    base_receipt=base_receipt,
                    reason_code="script_definition_missing_after_start",
                )
            else:
                self._repository.mark_script_finished(
                    occurrence.occurrence_key,
                    succeeded=False,
                    summary="free_plan_script_definition_missing",
                    receipt={
                        **base_receipt,
                        "status": "failed",
                        "reason_code": "script_definition_missing",
                    },
                )
            return
        if occurrence.script_sha256 != task.script_sha256:
            if receipt_status == "started":
                self._mark_script_effect_unknown(
                    task,
                    occurrence,
                    base_receipt=base_receipt,
                    reason_code="script_revision_mismatch_after_start",
                )
            else:
                self._repository.mark_script_finished(
                    occurrence.occurrence_key,
                    succeeded=False,
                    summary="free_plan_script_revision_mismatch",
                    receipt={
                        **base_receipt,
                        "status": "failed",
                        "reason_code": "script_revision_mismatch",
                    },
                )
            return
        script_content = json.dumps(
            task.script,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        request = FreePlanScriptRequest(
            schedule_id=task.schedule_id,
            schedule_revision=occurrence.plan_revision,
            occurrence_key=occurrence.occurrence_key,
            script_content=script_content,
            script_sha256=task.script_sha256,
            # Creation authority is not execution authority. The installed
            # capability executor checks the current target action itself.
            required_hard_permissions=frozenset(),
            execution=self._execution_for(task),
            scheduled_for=occurrence.scheduled_for,
            missed_scheduled_for=tuple(occurrence.missed_scheduled_for),
            make_up_instructions=occurrence.make_up_instructions,
            goal=task.goal,
        )
        if receipt_status == "started":
            reconcile = getattr(runner, "reconcile", None)
            if not callable(reconcile):
                self._mark_script_effect_unknown(
                    task,
                    occurrence,
                    base_receipt=base_receipt,
                    reason_code="script_reconciliation_unavailable",
                )
                return
            try:
                raw_result = reconcile(request)
            except Exception as exc:
                self._mark_script_effect_unknown(
                    task,
                    occurrence,
                    base_receipt=base_receipt,
                    reason_code="script_reconciliation_failed",
                    error_type=type(exc).__name__,
                )
                return
            self._finish_script_result(
                task,
                occurrence,
                base_receipt=base_receipt,
                raw_result=raw_result,
                event="schedule.script_reconciled",
            )
            return

        self._repository.mark_receipt(occurrence.occurrence_key, base_receipt)
        try:
            raw_result = runner.execute(request)
            self._finish_script_result(
                task,
                occurrence,
                base_receipt=base_receipt,
                raw_result=raw_result,
                event="schedule.script_finished",
            )
        except Exception as exc:
            failed = self._repository.mark_script_finished(
                occurrence.occurrence_key,
                succeeded=False,
                summary=f"{type(exc).__name__}: {exc}",
                receipt={
                    **base_receipt,
                    "status": "failed",
                    "reason_code": "script_runner_failed",
                    "error_type": type(exc).__name__,
                },
            )
            self._record_occurrence("schedule.script_failed", task, failed)

    def _finish_script_result(
        self,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
        *,
        base_receipt: Mapping[str, Any],
        raw_result: Any,
        event: str,
    ) -> None:
        succeeded, summary, receipt, result_status = _script_result(raw_result)
        result_receipt_status = _receipt_status(receipt)
        final_status = (
            "effect_unknown"
            if result_status == "effect_unknown"
            or result_receipt_status == "effect_unknown"
            else "completed"
            if succeeded
            else "blocked"
            if result_status == "blocked"
            else "failed"
        )
        finished = self._repository.mark_script_finished(
            occurrence.occurrence_key,
            succeeded=succeeded,
            summary=summary,
            receipt={**base_receipt, **receipt, "status": final_status},
        )
        self._record_occurrence(event, task, finished)

    def _mark_script_effect_unknown(
        self,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
        *,
        base_receipt: Mapping[str, Any],
        reason_code: str,
        error_type: str | None = None,
    ) -> None:
        receipt = {**base_receipt, **dict(occurrence.receipt or {})}
        receipt.update(
            {
                "status": "effect_unknown",
                "reason_code": reason_code,
                "recovered_from_claimed": True,
            }
        )
        if error_type is not None:
            receipt["error_type"] = error_type
        failed = self._repository.mark_script_finished(
            occurrence.occurrence_key,
            succeeded=False,
            summary=reason_code,
            receipt=receipt,
        )
        self._record_occurrence("schedule.script_effect_unknown", task, failed)

    def _reconcile(self, get_run: Callable[[str], HubRunState]) -> None:
        for occurrence in self._repository.list_submitted():
            if occurrence.run_id is None:
                continue
            try:
                state = get_run(occurrence.run_id)
            except Exception:
                continue
            if state.status not in TERMINAL_STATUSES:
                continue
            summary = state.failure_code or state.cancellation_reason or state.status.value
            finished = self._repository.mark_run_finished(
                occurrence.occurrence_key,
                state.status,
                summary,
            )
            try:
                task = self._repository.get(occurrence.schedule_id)
            except Exception:
                continue
            self._record_occurrence("schedule.finished", task, finished)

    def _notify_pending(self) -> None:
        submit = self._submit
        if submit is None:
            return
        for task, occurrence in self._repository.list_pending_notifications(
            limit=self.config.due_batch_size
        ):
            event = notification_event_for_occurrence(
                task,
                occurrence,
                execution=self._execution_for(task),
            )
            try:
                result = submit(event)
                self._repository.mark_notification_submitted(
                    occurrence.occurrence_key,
                    event_id=event.event_id,
                    run_id=result.run_id,
                )
            except Exception as exc:
                self._repository.defer_notification(
                    occurrence.occurrence_key,
                    retry_at=utc_now() + timedelta(seconds=5),
                )
                self._record_error(
                    "scheduler.notification_failed",
                    {
                        "schedule_id": task.schedule_id,
                        "occurrence_key": occurrence.occurrence_key,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    },
                )
            else:
                self._record_process_event(
                    {
                        "event": "schedule.notification_submitted",
                        "schedule_id": task.schedule_id,
                        "occurrence_key": occurrence.occurrence_key,
                        "run_id": result.run_id,
                    }
                )

    def _execution_for(self, task: ScheduledTask) -> ExecutionContext:
        provider = self._execution_context_provider
        if provider is None:
            return task.execution.model_copy(
                update={"model_route": None, "work_mode_id": None}
            )
        try:
            value = provider(task)
        except Exception:
            return task.execution.model_copy(
                update={"model_route": None, "work_mode_id": None}
            )
        if not isinstance(value, ExecutionContext):
            return task.execution.model_copy(
                update={"model_route": None, "work_mode_id": None}
            )
        return value

    @staticmethod
    def _run_active(
        task: ScheduledTask,
        get_run: Callable[[str], HubRunState],
    ) -> bool:
        if task.last_run_id is None:
            return False
        try:
            return get_run(task.last_run_id).status not in TERMINAL_STATUSES
        except Exception:
            return True

    def _record_occurrence(
        self,
        event: str,
        task: ScheduledTask,
        occurrence: ScheduleOccurrence,
    ) -> None:
        self._record_process_event(
            {
                "event": event,
                "schedule_id": task.schedule_id,
                "occurrence_key": occurrence.occurrence_key,
                "scheduled_for": occurrence.scheduled_for.isoformat(),
                "status": occurrence.status.value,
                "run_id": occurrence.run_id,
                "run_status": (
                    occurrence.run_status.value
                    if occurrence.run_status is not None
                    else None
                ),
            }
        )

    def _record_process_event(self, payload: dict[str, Any]) -> None:
        if self._recorder is not None:
            try:
                self._recorder.record_process_event(payload)
            except Exception as exc:
                _LOGGER.warning(
                    "Scheduler diagnostics failed (%s): %s",
                    payload["event"], type(exc).__name__,
                )

    def _record_error(self, name: str, payload: dict[str, Any]) -> None:
        if self._recorder is not None:
            try:
                self._recorder.record_error(
                    name=name, source_component="beichen.scheduler", payload=payload
                )
            except Exception as exc:
                _LOGGER.warning(
                    "Scheduler diagnostics failed (%s): %s", name, type(exc).__name__
                )

    def _notify_result(
        self,
        success: bool,
        result: Mapping[str, Any],
    ) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass


def _script_result(
    value: Any,
) -> tuple[bool, str | None, dict[str, Any], str]:
    """Normalize the narrow runner result without imposing its implementation."""
    if isinstance(value, bool):
        status = "completed" if value else "failed"
        return value, status, {}, status
    if isinstance(value, Mapping):
        status = _status_text(value.get("status", "completed"))
        succeeded = status in {"completed", "succeeded", "success", "ok"}
        reason_code = value.get("reason_code")
        message = value.get("message")
        summary = value.get("summary") or message or reason_code
        summary_text = str(summary) if summary is not None else status
        receipt = (
            dict(value.get("receipt", {}))
            if isinstance(value.get("receipt", {}), Mapping)
            else {}
        )
        if reason_code is not None:
            receipt.setdefault("reason_code", str(reason_code))
        if message is not None:
            receipt.setdefault("message", str(message))
        return (
            succeeded,
            summary_text,
            receipt,
            status,
        )
    status = _status_text(getattr(value, "status", "completed"))
    succeeded = status in {"completed", "succeeded", "success", "ok"}
    reason_code = getattr(value, "reason_code", None)
    message = getattr(value, "message", None)
    summary = getattr(value, "summary", None) or message or reason_code or status
    raw_receipt = getattr(value, "receipt", {})
    receipt = dict(raw_receipt) if isinstance(raw_receipt, Mapping) else {}
    if reason_code is not None:
        receipt.setdefault("reason_code", str(reason_code))
    if message is not None:
        receipt.setdefault("message", str(message))
    return (
        succeeded,
        str(summary),
        receipt,
        status,
    )


def _status_text(value: Any) -> str:
    value = getattr(value, "value", value)
    return str(value).lower()


def _receipt_status(receipt: Mapping[str, Any] | None) -> str | None:
    if not isinstance(receipt, Mapping):
        return None
    value = receipt.get("status")
    return _status_text(value) if value is not None else None
