from __future__ import annotations

import threading
from collections import deque
from datetime import datetime, timezone
from typing import Any, Callable

from .contracts import TaskRecord, TaskStatus


class QueueManager:
    def __init__(self, channel_limits: dict[str, int]) -> None:
        self.channel_limits = channel_limits
        self._pending: dict[str, deque[TaskRecord]] = {
            channel_id: deque() for channel_id in channel_limits
        }
        self._running: dict[str, TaskRecord] = {}
        self._running_by_channel = {channel_id: 0 for channel_id in channel_limits}
        self._completed = 0
        self._failed = 0
        self._cancelled = 0
        self._lock = threading.RLock()

    def enqueue(self, record: TaskRecord) -> None:
        with self._lock:
            self._pending.setdefault(record.request.route.channel_id, deque()).append(record)
            self._running_by_channel.setdefault(record.request.route.channel_id, 0)

    def take_dispatchable(self, available_slots: int) -> list[TaskRecord]:
        selected: list[TaskRecord] = []
        if available_slots <= 0:
            return selected
        with self._lock:
            for channel_id, pending in self._pending.items():
                limit = self.channel_limits.get(channel_id, 1)
                while (
                    pending
                    and self._running_by_channel.get(channel_id, 0) < limit
                    and len(selected) < available_slots
                ):
                    record = pending.popleft()
                    record.status = TaskStatus.RUNNING
                    record.started_at = datetime.now(timezone.utc)
                    self._running[record.task_id] = record
                    self._running_by_channel[channel_id] += 1
                    selected.append(record)
                if len(selected) >= available_slots:
                    break
        return selected

    def finish(self, task_id: str, *, failed: bool) -> None:
        with self._lock:
            record = self._running.pop(task_id, None)
            if record is None:
                return
            channel_id = record.request.route.channel_id
            self._running_by_channel[channel_id] = max(
                0,
                self._running_by_channel.get(channel_id, 1) - 1,
            )
            record.status = TaskStatus.FAILED if failed else TaskStatus.COMPLETED
            if failed:
                self._failed += 1
            else:
                self._completed += 1

    def cancel(
        self,
        task_id: str,
        *,
        before_running_release: Callable[[TaskRecord], None] | None = None,
    ) -> tuple[TaskRecord, bool] | None:
        """Remove one queued/running task and release its channel slot."""
        with self._lock:
            for pending in self._pending.values():
                for index, record in enumerate(pending):
                    if record.task_id != task_id:
                        continue
                    del pending[index]
                    record.status = TaskStatus.CANCELLED
                    self._cancelled += 1
                    return record, False

            record = self._running.get(task_id)
            if record is None:
                return None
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
            return record, True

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
