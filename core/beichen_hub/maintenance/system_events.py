from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from datetime import datetime
from typing import Any

from ..contracts import HubRunState, InboundEvent, RunId, SubmissionResult, utc_now
from ..system_event_journal import SystemEventJournal
from ..xingshi_graph.prompt_snapshot_repository import SQLitePromptSnapshotRepository


class SystemEventJournalMaintenance:
    component_name = "system_event_journal_maintenance"

    def __init__(
        self,
        journal: SystemEventJournal,
        *,
        retention_hours: int = 168,
        cleanup_hour: int = 0,
        check_interval_seconds: float = 60.0,
        prompt_snapshots: SQLitePromptSnapshotRepository | None = None,
        prompt_snapshot_retention_days: int = 7,
    ) -> None:
        self._journal = journal
        self.retention_hours = 168
        self.cleanup_hour = 0
        self.check_interval_seconds = check_interval_seconds
        self._prompt_snapshots = prompt_snapshots
        self.prompt_snapshot_retention_days = prompt_snapshot_retention_days
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._restart_watcher: threading.Thread | None = None
        self._pending_start: tuple[
            Callable[[InboundEvent], SubmissionResult],
            Callable[[RunId], HubRunState],
        ] | None = None
        self._last_checked_date: str | None = None
        self._last_result: dict[str, Any] | None = None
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
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                if self._stop.is_set():
                    self._pending_start = (submit_event, get_run)
                    watcher = self._restart_watcher
                    if watcher is None or not watcher.is_alive():
                        watcher = threading.Thread(
                            target=self._restart_after_stop,
                            args=(self._thread,),
                            name="beichen-system-event-journal-maintenance-restart",
                            daemon=True,
                        )
                        self._restart_watcher = watcher
                        watcher.start()
                return
            self._pending_start = None
            self._restart_watcher = None
            self._stop = threading.Event()
            self._thread = threading.Thread(
                target=self._loop,
                args=(self._stop,),
                name="beichen-system-event-journal-maintenance",
                daemon=True,
            )
            self._thread.start()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
            self._pending_start = None
        if thread is not None:
            thread.join(
                timeout=max(
                    1.0,
                    min(self.check_interval_seconds, 5.0),
                )
            )
        with self._lock:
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
            self.start(submit_event=pending[0], get_run=pending[1])

    def run_once(self, *, now: datetime | None = None) -> dict[str, Any]:
        current = utc_now() if now is None else now
        try:
            result = self._journal.cleanup(
                now=current,
                retention_hours=self.retention_hours,
            )
            if self._prompt_snapshots is not None:
                result["prompt_snapshots"] = self._prompt_snapshots.cleanup(
                    now=current,
                    retention_days=self.prompt_snapshot_retention_days,
                )
        except Exception as exc:
            self._notify_result(
                False,
                {"status": "failed", "error": type(exc).__name__},
            )
            raise
        with self._lock:
            self._last_checked_date = current.date().isoformat()
            self._last_result = result
        self._notify_result(True, result)
        return result

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": "running" if thread and thread.is_alive() else "stopped",
                "retention_hours": self.retention_hours,
                "cleanup_hour": self.cleanup_hour,
                "last_checked_date": self._last_checked_date,
                "last_result": self._last_result,
            }

    def _loop(self, stop_event: threading.Event) -> None:
        while not stop_event.wait(self.check_interval_seconds):
            current = utc_now()
            day = current.date().isoformat()
            with self._lock:
                already_checked = self._last_checked_date == day
            if not already_checked:
                try:
                    self.run_once(now=current)
                except Exception:
                    continue

    def _notify_result(self, success: bool, result: Mapping[str, Any]) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass
