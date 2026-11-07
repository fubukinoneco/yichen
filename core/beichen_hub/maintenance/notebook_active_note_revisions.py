from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from datetime import datetime
from typing import Any

from ..contracts import HubRunState, InboundEvent, RunId, SubmissionResult, utc_now
from ..xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository


class NotebookActiveNoteRevisionMaintenance:
    """Keep the active-note inspection trail within its seven-day window."""

    component_name = "notebook_active_note_revision_maintenance"

    def __init__(
        self,
        repository: SQLiteNotebookV3Repository,
        *,
        retention_days: int = 7,
        cleanup_hour: int = 3,
        check_interval_seconds: float = 60.0,
    ) -> None:
        if retention_days < 1:
            raise ValueError("retention_days must be positive")
        if cleanup_hour < 0 or cleanup_hour > 23:
            raise ValueError("cleanup_hour must be within 0..23")
        if check_interval_seconds <= 0:
            raise ValueError("check_interval_seconds must be positive")
        self._repository = repository
        self.retention_days = retention_days
        self.cleanup_hour = cleanup_hour
        self.check_interval_seconds = check_interval_seconds
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._last_scheduled_date: str | None = None
        self._last_result: dict[str, Any] | None = None
        self._last_error: str | None = None
        self._result_observer: Callable[[bool, Mapping[str, Any]], None] | None = None

    def bind_result_observer(
        self,
        observer: Callable[[bool, Mapping[str, Any]], None] | None,
    ) -> None:
        self._result_observer = observer

    def start(
        self,
        *,
        submit_event: Callable[[InboundEvent], SubmissionResult],
        get_run: Callable[[RunId], HubRunState],
    ) -> None:
        # This owner has no inbound work; the runtime signature keeps it a
        # standard event source so its lifecycle is supervised consistently.
        del submit_event, get_run
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._stop = threading.Event()
            stop_event = self._stop
        self._run_automatic(now=utc_now())
        thread = threading.Thread(
            target=self._loop,
            args=(stop_event,),
            name="beichen-notebook-active-note-revision-maintenance",
            daemon=True,
        )
        with self._lock:
            self._thread = thread
        thread.start()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
        if thread is not None:
            thread.join(timeout=max(1.0, min(self.check_interval_seconds, 5.0)))
        with self._lock:
            if thread is None or not thread.is_alive():
                self._thread = None

    def run_once(self, *, now: datetime | None = None) -> dict[str, Any]:
        current = utc_now() if now is None else now
        try:
            result = self._repository.cleanup_active_note_revisions(
                now=current,
                retention_days=self.retention_days,
            )
        except Exception as exc:
            with self._lock:
                self._last_error = type(exc).__name__
            self._notify_result(False, {"status": "failed", "error": type(exc).__name__})
            raise
        with self._lock:
            self._last_result = result
            self._last_error = None
        self._notify_result(True, result)
        return result

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": "running" if thread and thread.is_alive() else "stopped",
                "retention_days": self.retention_days,
                "cleanup_hour": self.cleanup_hour,
                "last_scheduled_date": self._last_scheduled_date,
                "last_result": self._last_result,
                "last_error": self._last_error,
            }

    def _loop(self, stop_event: threading.Event) -> None:
        while not stop_event.wait(self.check_interval_seconds):
            current = utc_now()
            if current.hour < self.cleanup_hour:
                continue
            day = current.date().isoformat()
            with self._lock:
                already_scheduled = self._last_scheduled_date == day
            if already_scheduled:
                continue
            if self._run_automatic(now=current):
                with self._lock:
                    self._last_scheduled_date = day

    def _run_automatic(self, *, now: datetime) -> bool:
        try:
            self.run_once(now=now)
        except Exception:
            return False
        return True

    def _notify_result(self, success: bool, result: Mapping[str, Any]) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass
