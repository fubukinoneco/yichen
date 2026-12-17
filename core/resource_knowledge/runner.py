from __future__ import annotations

from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from threading import Event, Lock
from typing import TYPE_CHECKING

from .tasks import KnowledgeError, Task, TaskBook, fault_code, task_event

if TYPE_CHECKING:
    from core.beichen_hub.application import BeichenApplication


class KnowledgeTaskRunner:
    """Host-owned admission into the normal Beichen Run scheduler."""

    def __init__(self, book: TaskBook, application: Callable[[], BeichenApplication], *, stop: Event | None = None):
        self.book = book
        self._application_factory = application
        self._application: BeichenApplication | None = None
        self._stop = stop if stop is not None else Event()
        self._owner = Lock()
        self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="resource-knowledge")

    def enqueue(self, task: Task) -> str:
        with self._owner:
            if self._stop.is_set():
                self.book.finish(task, completed=False, error="knowledge.beichen_interrupted")
                raise KnowledgeError("knowledge.route_unavailable")
            self._executor.submit(self._run, task)
        return task.id

    def _run(self, task: Task) -> None:
        if self._stop.is_set():
            self.book.finish(task, completed=False, error="knowledge.beichen_interrupted")
            return
        try:
            from core.beichen_hub.contracts import HubRunStatus

            if self._application is None:
                self._application = self._application_factory()
            if self._stop.is_set():
                raise KnowledgeError("knowledge.beichen_interrupted")
            self.book.prepare(task)
            if self._stop.is_set():
                raise KnowledgeError("knowledge.beichen_interrupted")
            runtime = self._application.runtime
            event = task_event(task, workspace_id=self.book.workspace_id, person_id=self.book.person_id)
            submitted = runtime.submit_event_with_acceptance(
                event, on_accepted=lambda receipt: self.book.admitted(task, str(receipt.run_id)),
            )
            run_id = submitted.run_id
            if not submitted.scheduled:
                raise KnowledgeError("knowledge.beichen_not_scheduled")
            while True:
                state = runtime.get_run(run_id)
                if state.status == HubRunStatus.COMPLETED:
                    self.book.finish(task, completed=True)
                    return
                if state.status in {HubRunStatus.FAILED, HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT}:
                    self.book.finish(task, completed=False,
                                     error=state.failure_code or f"knowledge.beichen_{state.status.value}")
                    return
                if state.status in {HubRunStatus.WAITING_FOR_INPUT, HubRunStatus.WAITING_FOR_CONFIRMATION}:
                    runtime.cancel_run(run_id, reason="knowledge_task_needs_interaction")
                    raise KnowledgeError("knowledge.beichen_needs_interaction")
                if self._stop.wait(0.5):
                    runtime.cancel_run(run_id, reason="knowledge_workspace_closing")
                    raise KnowledgeError("knowledge.beichen_interrupted")
        except Exception as exc:
            self.book.finish(task, completed=False, error=fault_code(exc, "knowledge.beichen_unavailable"))

    def close(self) -> None:
        with self._owner:
            self._stop.set()
        self._executor.shutdown(wait=True)
        if self._application is not None:
            self._application.stop()
