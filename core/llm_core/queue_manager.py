from __future__ import annotations

import threading
from collections import deque
from datetime import datetime, timezone
from typing import Any, Callable

from .contracts import TaskRecord, TaskStatus


class QueueManager:
    def __init__(self, channel_limits: dict[str, int]) -> None:
        self.channel_limits = dict(channel_limits)
        self._pending: dict[str, deque[TaskRecord]] = {
            channel_id: deque() for channel_id in channel_limits
        }
        self._running: dict[str, TaskRecord] = {}
        self._running_by_channel = {channel_id: 0 for channel_id in channel_limits}
        self._ready_channels: deque[str] = deque()
        self._completed = 0
        self._failed = 0
        self._cancelled = 0
        self._lock = threading.RLock()

    def enqueue(self, record: TaskRecord) -> None:
        with self._lock:
            channel_id = record.request.route.channel_id
            pending = self._pending.setdefault(channel_id, deque())
            if not pending:
                self._ready_channels.append(channel_id)
            pending.append(record)
            self._running_by_channel.setdefault(channel_id, 0)

    def update_limits(self, channel_limits: dict[str, int]) -> None:
        with self._lock:
            self.channel_limits = dict(channel_limits)
            for channel_id in channel_limits:
                self._pending.setdefault(channel_id, deque())
                self._running_by_channel.setdefault(channel_id, 0)
            for channel_id in self._pending.keys() - channel_limits.keys():
                self._prune(channel_id)

    def take_dispatchable(self, available_slots: int) -> list[TaskRecord]:
        selected: list[TaskRecord] = []
        if available_slots <= 0:
            return selected
        with self._lock:
            blocked = 0
            while self._ready_channels and len(selected) < available_slots and blocked < len(self._ready_channels):
                channel_id = self._ready_channels.popleft()
                pending = self._pending[channel_id]
                limit = self.channel_limits.get(channel_id, 1)
                if self._running_by_channel.get(channel_id, 0) < limit:
                    record = pending.popleft()
                    record.status = TaskStatus.RUNNING
                    record.started_at = datetime.now(timezone.utc)
                    self._running[record.task_id] = record
                    self._running_by_channel[channel_id] += 1
                    selected.append(record)
                    blocked = 0
                else:
                    blocked += 1
                if pending:
                    self._ready_channels.append(channel_id)
        return selected

    def finish(self, task_id: str, *, failed: bool, cancelled: bool = False) -> None:
        with self._lock:
            record = self._running.pop(task_id, None)
            if record is None:
                return
            channel_id = record.request.route.channel_id
            self._running_by_channel[channel_id] = max(
                0,
                self._running_by_channel.get(channel_id, 1) - 1,
            )
            record.status = (TaskStatus.CANCELLED if cancelled else
                             TaskStatus.FAILED if failed else TaskStatus.COMPLETED)
            if cancelled:
                self._cancelled += 1
            elif failed:
                self._failed += 1
            else:
                self._completed += 1
            self._prune(channel_id)

    def cancel(
        self,
        task_id: str,
        *,
        before_running_release: Callable[[TaskRecord], None] | None = None,
        retain_running: bool = False,
    ) -> tuple[TaskRecord, bool] | None:
        """Remove one queued/running task and release its channel slot."""
        with self._lock:
            for channel_id, pending in self._pending.items():
                for index, record in enumerate(pending):
                    if record.task_id != task_id:
                        continue
                    del pending[index]
                    if not pending:
                        self._ready_channels.remove(channel_id)
                        self._prune(channel_id)
                    record.status = TaskStatus.CANCELLED
                    self._cancelled += 1
                    return record, False

            record = self._running.get(task_id)
            if record is None:
                return None
            if retain_running:
                return record, True
            if before_running_release is not None:
                before_running_release(record)
            self._running.pop(task_id, None)
            channel_id = record.request.route.channel_id
            self._running_by_channel[channel_id] = max(
                0,
                self._running_by_channel.get(channel_id, 1) - 1,
            )
            record.status = TaskStatus.CANCELLED
            self._cancelled += 1
            self._prune(channel_id)
            return record, True

    def _prune(self, channel_id: str) -> None:
        if (channel_id not in self.channel_limits and not self._pending.get(channel_id)
                and not self._running_by_channel.get(channel_id)):
            self._pending.pop(channel_id, None)
            self._running_by_channel.pop(channel_id, None)

    def snapshot(self) -> list[TaskRecord]:
        with self._lock:
            records = [
                record.model_copy(deep=True)
                for pending in self._pending.values()
                for record in pending
            ]
            records.extend(
                record.model_copy(deep=True)
                for record in self._running.values()
            )
            return sorted(records, key=lambda record: record.submitted_at)

    def clear(self) -> None:
        with self._lock:
            for pending in self._pending.values():
                pending.clear()
            self._ready_channels.clear()
            self._running.clear()
            for channel_id in self._running_by_channel:
                self._running_by_channel[channel_id] = 0

    def stats(self, *, blocked_after_seconds: float) -> dict[str, Any]:
        now = datetime.now(timezone.utc)
        with self._lock:
            channels: dict[str, Any] = {}
            blocked = 0
            for channel_id, pending in self._pending.items():
                running_records = [
                    item
                    for item in self._running.values()
                    if item.request.route.channel_id == channel_id
                ]
                channel_blocked = sum(
                    1
                    for item in running_records
                    if item.started_at
                    and (now - item.started_at).total_seconds()
                    >= blocked_after_seconds
                )
                blocked += channel_blocked
                channels[channel_id] = {
                    "queued": len(pending),
                    "running": len(running_records),
                    "blocked": channel_blocked,
                    "max_concurrent": self.channel_limits.get(channel_id, 1),
                }
            return {
                "queued": sum(len(item) for item in self._pending.values()),
                "running": len(self._running),
                "blocked": blocked,
                "completed": self._completed,
                "failed": self._failed,
                "cancelled": self._cancelled,
                "channels": channels,
            }
