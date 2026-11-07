from __future__ import annotations

import json
import os
import queue
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

from .artifacts import ArtifactManager
from .config_store import ConfigStore
from .contracts import (
    ErrorInfo,
    EventType,
    LLMEvent,
    LLMRequest,
    TaskRecord,
    TaskStatus,
    TimingInfo,
)
from .debug import DebugEvent, DebugLogger, redact
from .llm_manager import LLMManager
from .llm_message_processor import LLMMessageProcessor, MessageProcessorError
from .local_deploy.sovits_contract import SovitsPaths
from .queue_manager import QueueManager
from .remote_call.base import ProviderError, ProviderEvent
from .remote_call.http_transport import provider_request_timeout
from .retry import RetryDecision, classify_exception, retry_decision


@dataclass
class _TaskOwnership:
    generation: int
    capacity_owned: bool = True
    worker_slot_owned: bool = False
    executor_generation: int | None = None
    terminal_owner: str | None = None


def _retry_within_deadline(
    decision: RetryDecision,
    deadline: float | None,
) -> RetryDecision:
    if (
        not decision.retry
        or deadline is None
        or time.monotonic() + decision.delay_seconds < deadline
    ):
        return decision
    return RetryDecision(retry=False, delay_seconds=0.0, reconnect=False)


class LLMCoreRuntime:
    def __init__(
        self,
        config_dir: str | Path | None = None,
        *,
        process_observer: Callable[[dict[str, Any]], None] | None = None,
        sovits_paths: SovitsPaths | None = None,
        channels_default_available: bool = False,
    ) -> None:
        self._process_observer = process_observer
        self.sovits_paths = sovits_paths
        self.config_store = ConfigStore(config_dir, channels_default_available=channels_default_available)
        self.runtime_config, self.debug_config, self.channels_config = (
            self.config_store.load_all()
        )
        self.debug = DebugLogger(self.debug_config)
        self._lifecycle_lock = threading.RLock()
        self._generation = 1
        self._running = False
        self._accept_events = False
        self._stop_event = threading.Event()
        self._wake_event = threading.Event()
        self._coordinator: threading.Thread | None = None
        self._executor: ThreadPoolExecutor | None = None
        self._executor_generation = 0
        self._active_workers = 0
        self._worker_lock = threading.Lock()
        self._task_ownership: dict[str, _TaskOwnership] = {}
        self._task_cancellations_lock = threading.RLock()
        self._task_cancellations: dict[str, threading.Event] = {}
        self._output_queue: queue.Queue[LLMEvent] = queue.Queue(
            maxsize=self.runtime_config.output_queue_size
        )
        self._build_generation()
        self._observe(
            "runtime.initialized",
            config_dir=str(self.config_store.config_dir),
            worker_threads=self.runtime_config.worker_threads,
            task_capacity=self.runtime_config.input_queue_size,
            channels=[
                {
                    "channel_id": channel.channel_id,
                    "provider_id": channel.provider_id,
                    "enabled": channel.enabled,
                    "model_count": len(channel.models),
                }
                for channel in self.channels_config.channels
            ],
        )

    def start(self) -> None:
        with self._lifecycle_lock:
            if self._running:
                return
            self._start_generation()
            self._observe("runtime.started")

    def stop(self) -> None:
        with self._lifecycle_lock:
            if not self._running:
                return
            self._pause_generation()
            self.manager.close()
            self._generation += 1
            self._build_generation()
            self._observe("runtime.stopped")

    def submit(self, request: LLMRequest | dict[str, Any]) -> str:
        try:
            record = self.processor.prepare(request)
        except MessageProcessorError as exc:
            self.debug.emit(
                DebugEvent(
                    module=exc.code.split("-", 1)[0],
                    code=exc.code,
                    level="ERROR",
                    description=str(exc),
                )
            )
            raise
        self._observe(
            "request.prepared",
            record=record,
            stream=record.request.stream,
            metadata_keys=sorted(record.request.metadata),
        )
        try:
            channel, model = self.manager.validate(record.request)
        except ProviderError as exc:
            self._observe(
                "request.rejected",
                record=record,
                error=exc.error.model_dump(mode="json"),
            )
            self._log_error(record, exc.error)
            self._emit(record, EventType.TASK_FAILED, error=exc.error)
            return record.task_id
        self._observe(
            "request.validated",
            record=record,
            provider_id=channel.provider_id,
            adapter=channel.adapter,
            provider_model=model.provider_model,
            channel_max_concurrent=channel.max_concurrent,
            model_operations=sorted(str(item) for item in model.operations),
            model_capabilities=sorted(model.capabilities),
        )
        cancellation = threading.Event()
        with self._task_cancellations_lock:
            self._task_cancellations[record.task_id] = cancellation
        try:
            # The coordinator takes this lock before dispatch, so capacity
            # ownership is published before the task can acquire a worker.
            with self._worker_lock:
                self.processor.enqueue(record)
                self._task_ownership[record.task_id] = _TaskOwnership(
                    generation=record.generation
                )
        except MessageProcessorError as exc:
            with self._task_cancellations_lock:
                self._task_cancellations.pop(record.task_id, None)
            self.debug.emit(
                DebugEvent(
                    module=exc.code.split("-", 1)[0],
                    code=exc.code,
                    level="ERROR",
                    description=str(exc),
                    task_id=record.task_id,
                    request_id=record.request.request_id,
                    trace_id=record.request.trace_id,
                    channel_id=record.request.route.channel_id,
                    model_id=record.request.route.model_id,
                )
            )
            raise
        self._observe(
            "request.enqueued",
            record=record,
            input_queue_size=self._input_queue.qsize(),
        )
        self._wake_event.set()
        return record.task_id

    def cancel(self, task_id: str) -> bool:
        """Cancel one Core task without leaving its channel occupied."""
        with self._worker_lock:
            ownership = self._task_ownership.get(task_id)
            if ownership is None or ownership.generation != self._generation:
                return False
            if ownership.terminal_owner == "worker":
                return False
            if ownership.terminal_owner == "cancel":
                return True
            with self._task_cancellations_lock:
                cancellation = self._task_cancellations.get(task_id)
                if cancellation is None:
                    return False
                ownership.terminal_owner = "cancel"
                cancellation.set()

        record = self._remove_input_task(task_id)
        was_running = False
        if record is None:

            def retire_running_transport(running: TaskRecord) -> None:
                try:
                    self.manager.reconnect(running.request.route.channel_id)
                except Exception as exc:
                    self._observe(
                        "task.cancel_transport_retire_failed",
                        record=running,
                        exception_type=type(exc).__name__,
                        exception_message=str(exc),
                    )

            cancelled = self.queue_manager.cancel(
                task_id,
                before_running_release=retire_running_transport,
            )
            if cancelled is not None:
                record, was_running = cancelled

        worker_attached = False
        if record is not None:
            record.status = TaskStatus.CANCELLED
            if was_running:
                worker_attached = self._detach_running_task(record)
            self._emit_cancelled(record)
            self._release_task_capacity(record, remove_ownership=True)
            if not worker_attached:
                with self._task_cancellations_lock:
                    self._task_cancellations.pop(task_id, None)
        self._wake_event.set()
        self._observe(
            "task.cancelled",
            record=record,
            task_id=task_id,
            was_running=was_running,
        )
        return True

    def _release_task_capacity(
        self,
        record: TaskRecord,
        *,
        remove_ownership: bool,
    ) -> None:
        release_capacity = False
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return
            if ownership.capacity_owned:
                ownership.capacity_owned = False
                release_capacity = True
            if remove_ownership and ownership.executor_generation is None:
                self._task_ownership.pop(record.task_id, None)
        if release_capacity:
            self._capacity.release()

    def _detach_running_task(self, record: TaskRecord) -> bool:
        release_capacity = False
        retired_executor: ThreadPoolExecutor | None = None
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return False
            if ownership.capacity_owned:
                ownership.capacity_owned = False
                release_capacity = True
            worker_attached = ownership.worker_slot_owned
            if worker_attached:
                ownership.worker_slot_owned = False
                self._active_workers = max(0, self._active_workers - 1)
                if (
                    self._running
                    and self._executor is not None
                    and ownership.executor_generation == self._executor_generation
                ):
                    retired_executor = self._executor
                    self._executor_generation += 1
                    self._executor = self._new_executor(self._executor_generation)
            active_workers = self._active_workers
        if release_capacity:
            self._capacity.release()
        if retired_executor is not None:
            retired_executor.shutdown(wait=False, cancel_futures=False)
        self._observe(
            "task.worker_detached",
            record=record,
            active_workers=active_workers,
            worker_limit=self.runtime_config.worker_threads,
        )
        return worker_attached

    def _finish_task_ownership(self, record: TaskRecord) -> int:
        release_capacity = False
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is not None and ownership.generation == record.generation:
                if ownership.worker_slot_owned:
                    ownership.worker_slot_owned = False
                    self._active_workers = max(0, self._active_workers - 1)
                if ownership.capacity_owned:
                    ownership.capacity_owned = False
                    release_capacity = True
                self._task_ownership.pop(record.task_id, None)
            active_workers = self._active_workers
        if release_capacity:
            self._capacity.release()
        return active_workers

    def _claim_worker_terminal(self, record: TaskRecord) -> bool:
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return True
            if ownership.terminal_owner is not None:
                return False
            ownership.terminal_owner = "worker"
            return True

    def _task_terminal_owner(self, record: TaskRecord) -> str | None:
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return None
            return ownership.terminal_owner

    def get_event(self, timeout: float | None = None) -> LLMEvent:
        return self._output_queue.get(timeout=timeout)

    def get_event_nowait(self) -> LLMEvent:
        return self._output_queue.get_nowait()

    def put_events_back(self, events: list[LLMEvent]) -> None:
        for event in events:
            self._output_queue.put(event)

    def health_snapshot(self, *, check_sovits_runtime: bool = True) -> dict[str, Any]:
        stats = self.queue_manager.stats(
            blocked_after_seconds=self.runtime_config.blocked_task_seconds
        )
        if not self._running:
            status = "stopped"
        elif stats["blocked"]:
            status = "degraded"
        else:
            status = "healthy"
        return {
            "status": status,
            "generation": self._generation,
            "processor": {
                "running": self._running,
                "input_queue_size": self._input_queue.qsize(),
                "output_queue_size": self._output_queue.qsize(),
                "active_workers": self._active_workers,
                "worker_limit": self.runtime_config.worker_threads,
            },
            "queue": stats,
            "channels": self.manager.health() if check_sovits_runtime else self.manager.health(check_sovits_runtime=False),
            "timestamp": datetime.now(timezone.utc).isoformat(),
        }

    def reload_repair(self) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._observe("repair.reload.started")
            new_config = self.config_store.load_all()
            current = self.queue_manager.stats(
                blocked_after_seconds=self.runtime_config.blocked_task_seconds
            )
            task_count = (
                self._input_queue.qsize() + current["queued"] + current["running"]
            )
            if task_count > new_config[0].input_queue_size:
                raise RuntimeError(
                    "new input_queue_size is smaller than the tasks that must be restored"
                )
            was_running = self._running
            if was_running:
                self._pause_generation()
            records = self._drain_input()
            records.extend(self.queue_manager.snapshot())
            records = self._deduplicate(records)
            snapshot_path = self._write_recovery_snapshot(records)
            old_manager = self.manager
            self._generation += 1
            self.runtime_config, self.debug_config, self.channels_config = new_config
            self.debug = DebugLogger(self.debug_config)
            self._build_generation()
            for record in records:
                record.generation = self._generation
                record.status = TaskStatus.QUEUED
                record.attempt = 1
                record.sequence = 0
                record.started_at = None
                record.first_event_at = None
                if not self._capacity.acquire(blocking=False):
                    raise RuntimeError(
                        "recovery snapshot exceeds configured task capacity"
                    )
                self._input_queue.put_nowait(record)
                self._task_ownership[record.task_id] = _TaskOwnership(
                    generation=record.generation
                )
                with self._task_cancellations_lock:
                    self._task_cancellations[record.task_id] = threading.Event()
            old_manager.close()
            if was_running:
                self._start_generation()
            snapshot_path.unlink(missing_ok=True)
            result = {
                "action": "reload_repair",
                "status": "completed",
                "restored_tasks": len(records),
                "generation": self._generation,
            }
            self._observe("repair.reload.completed", result=result)
            return result

    def full_restart(self) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._observe("repair.full_restart.started")
            new_config = self.config_store.load_all()
            was_running = self._running
            if was_running:
                self._pause_generation()
            discarded = len(self._drain_input()) + len(self.queue_manager.snapshot())
            old_manager = self.manager
            self._generation += 1
            self.runtime_config, self.debug_config, self.channels_config = new_config
            self.debug = DebugLogger(self.debug_config)
            self._clear_output()
            self._snapshot_path().unlink(missing_ok=True)
            self._build_generation()
            old_manager.close()
            if was_running:
                self._start_generation()
            result = {
                "action": "full_restart",
                "status": "completed",
                "discarded_tasks": discarded,
                "generation": self._generation,
            }
            self._observe("repair.full_restart.completed", result=result)
            return result

    def _build_generation(self) -> None:
        with self._worker_lock:
            self._active_workers = 0
            self._task_ownership = {}
            self._executor_generation = 0
        self.artifacts = ArtifactManager(
            self.runtime_config.media,
            base_dir=self.config_store.config_dir.parent.parent.parent,
        )
        self.manager = LLMManager(
            self.channels_config,
            self.runtime_config,
            self.artifacts,
            sovits_paths=self.sovits_paths,
        )
        self.queue_manager = QueueManager(self.manager.channel_limits())
        self._input_queue: queue.Queue[TaskRecord] = queue.Queue(
            maxsize=self.runtime_config.input_queue_size
        )
        self._capacity = threading.BoundedSemaphore(
            self.runtime_config.input_queue_size
        )
        with self._task_cancellations_lock:
            self._task_cancellations = {}
        self.processor = LLMMessageProcessor(
            self._input_queue,
            lambda: self._generation,
            lambda: self._running,
            lambda: self._capacity.acquire(blocking=False),
            self._capacity.release,
        )
        self._stop_event = threading.Event()
        self._wake_event = threading.Event()

    def _start_generation(self) -> None:
        with self._worker_lock:
            self._executor_generation += 1
            self._executor = self._new_executor(self._executor_generation)
        self._accept_events = True
        self._running = True
        self._coordinator = threading.Thread(
            target=self._coordinate,
            name=f"llm-core-g{self._generation}",
            daemon=True,
        )
        self._coordinator.start()

    def _new_executor(self, executor_generation: int) -> ThreadPoolExecutor:
        return ThreadPoolExecutor(
            max_workers=self.runtime_config.worker_threads,
            thread_name_prefix=(
                f"llm-worker-g{self._generation}-e{executor_generation}"
            ),
        )

    def _pause_generation(self) -> None:
        self._accept_events = False
        self._running = False
        self._stop_event.set()
        self._wake_event.set()
        if self._coordinator is not None:
            self._coordinator.join(timeout=2)
        if self._executor is not None:
            self._executor.shutdown(wait=False, cancel_futures=True)
        self._coordinator = None
        self._executor = None

    def _coordinate(self) -> None:
        while not self._stop_event.is_set():
            self._drain_input_to_channels()
            with self._worker_lock:
                available = self.runtime_config.worker_threads - self._active_workers
            records = self.queue_manager.take_dispatchable(available)
            for record in records:
                with self._worker_lock:
                    ownership = self._task_ownership.get(record.task_id)
                    if (
                        ownership is None
                        or ownership.generation != record.generation
                        or self._is_task_cancelled(record.task_id)
                    ):
                        continue
                    executor = self._executor
                    assert executor is not None
                    ownership.worker_slot_owned = True
                    ownership.executor_generation = self._executor_generation
                    self._active_workers += 1
                    executor.submit(self._run_task, record)
                    active_workers = self._active_workers
                self._observe(
                    "task.dispatched",
                    record=record,
                    active_workers=active_workers,
                    worker_limit=self.runtime_config.worker_threads,
                )
            if not records:
                self._wake_event.wait(self.runtime_config.coordinator_interval_seconds)
                self._wake_event.clear()

    def _drain_input_to_channels(self) -> None:
        while True:
            try:
                record = self._input_queue.get_nowait()
            except queue.Empty:
                return
            if self._is_task_cancelled(record.task_id):
                record.status = TaskStatus.CANCELLED
                self._emit_cancelled(record)
                self._release_task_capacity(record, remove_ownership=True)
                with self._task_cancellations_lock:
                    self._task_cancellations.pop(record.task_id, None)
                continue
            self.queue_manager.enqueue(record)
            if self._is_task_cancelled(record.task_id):
                cancelled = self.queue_manager.cancel(record.task_id)
                if cancelled is not None:
                    cancelled_record, was_running = cancelled
                    if not was_running:
                        self._emit_cancelled(cancelled_record)
                        self._release_task_capacity(
                            cancelled_record, remove_ownership=True
                        )
                        with self._task_cancellations_lock:
                            self._task_cancellations.pop(record.task_id, None)
                continue
            self._observe(
                "task.channel_queued",
                record=record,
                channel_stats=self.queue_manager.stats(
                    blocked_after_seconds=self.runtime_config.blocked_task_seconds
                )["channels"].get(record.request.route.channel_id, {}),
            )

    def _run_task(self, record: TaskRecord) -> None:
        failed = True
        manager = self.manager
        retry_settings = self.runtime_config.retry
        provider_deadline = (
            None
            if retry_settings.total_timeout_seconds is None
            else time.monotonic() + retry_settings.total_timeout_seconds
        )
        try:
            if self._is_task_cancelled(record.task_id):
                return
            self._observe("task.worker_started", record=record)
            self._emit(record, EventType.TASK_STARTED)
            while True:
                if self._is_task_cancelled(record.task_id):
                    return
                remaining_timeout = (
                    None
                    if provider_deadline is None
                    else provider_deadline - time.monotonic()
                )
                if remaining_timeout is not None and remaining_timeout <= 0:
                    error = ErrorInfo(
                        code="QUEUE-003",
                        module="QUEUE",
                        message="provider request exceeded its total timeout budget",
                        retryable=True,
                        details={"timeout_subtype": "total_budget"},
                    )
                    self._log_error(record, error)
                    self._emit(record, EventType.TASK_FAILED, error=error)
                    return
                emitted_stream_content = False
                try:
                    self._observe(
                        "provider.call_started",
                        record=record,
                        attempt=record.attempt,
                        stream=record.request.stream,
                    )
                    with provider_request_timeout(
                        remaining_timeout,
                        cancellation_check=lambda: self._is_task_cancelled(
                            record.task_id
                        ),
                    ):
                        if record.request.stream:
                            self._emit(record, EventType.STREAM_STARTED)
                            completed = False
                            for provider_event in manager.stream(record.request):
                                if self._is_task_cancelled(record.task_id):
                                    return
                                if provider_event.kind == "delta":
                                    emitted_stream_content = True
                                    self._emit(
                                        record,
                                        EventType.STREAM_DELTA,
                                        provider_event=provider_event,
                                    )
                                elif provider_event.kind == "progress":
                                    self._emit(
                                        record,
                                        EventType.TASK_PROGRESS,
                                        provider_event=provider_event,
                                    )
                                elif provider_event.kind == "completed":
                                    completed = True
                                    self._emit(
                                        record,
                                        EventType.TASK_COMPLETED,
                                        provider_event=provider_event,
                                    )
                            if not completed:
                                self._emit(record, EventType.TASK_COMPLETED)
                        else:
                            result = manager.execute(
                                record.request,
                                progress=lambda event: self._handle_progress(record, event),
                                resume_state=record.provider_state,
                            )
                            if self._is_task_cancelled(record.task_id):
                                return
                            self._emit(
                                record,
                                EventType.TASK_COMPLETED,
                                data=result.data,
                                artifacts=result.artifacts,
                                usage=result.usage,
                            )
                    failed = False
                    self._observe(
                        "provider.call_completed",
                        record=record,
                        attempt=record.attempt,
                    )
                    return
                except ProviderError as exc:
                    if self._is_task_cancelled(record.task_id):
                        return
                    decision = retry_decision(
                        exc.error,
                        record.attempt,
                        retry_settings,
                        retry_after=exc.retry_after,
                    )
                    decision = _retry_within_deadline(decision, provider_deadline)
                    self._observe(
                        "provider.call_failed",
                        record=record,
                        attempt=record.attempt,
                        error=exc.error.model_dump(mode="json"),
                        retry=decision.retry,
                        retry_delay_seconds=decision.delay_seconds,
                        reconnect=decision.reconnect,
                    )
                    if not decision.retry:
                        self._log_error(record, exc.error)
                        self._emit(record, EventType.TASK_FAILED, error=exc.error)
                        return
                    if record.request.stream and emitted_stream_content:
                        self._emit(
                            record,
                            EventType.STREAM_RESET,
                            data={"reason": exc.error.message},
                        )
                    if decision.reconnect:
                        manager.reconnect(record.request.route.channel_id)
                    if self._wait_for_retry_or_cancellation(
                        record.task_id, decision.delay_seconds
                    ):
                        return
                    record.attempt += 1
                except Exception as exc:
                    if self._is_task_cancelled(record.task_id):
                        return
                    error = classify_exception(exc)
                    decision = retry_decision(
                        error,
                        record.attempt,
                        retry_settings,
                    )
                    decision = _retry_within_deadline(decision, provider_deadline)
                    self._observe(
                        "provider.call_failed",
                        record=record,
                        attempt=record.attempt,
                        error=error.model_dump(mode="json"),
                        retry=decision.retry,
                        retry_delay_seconds=decision.delay_seconds,
                        reconnect=decision.reconnect,
                    )
                    if not decision.retry:
                        self._log_error(record, error)
                        self._emit(record, EventType.TASK_FAILED, error=error)
                        return
                    if record.request.stream and emitted_stream_content:
                        self._emit(
                            record,
                            EventType.STREAM_RESET,
                            data={"reason": error.message},
                        )
                    if decision.reconnect:
                        manager.reconnect(record.request.route.channel_id)
                    if self._wait_for_retry_or_cancellation(
                        record.task_id, decision.delay_seconds
                    ):
                        return
                    record.attempt += 1
        finally:
            if record.generation == self._generation:
                terminal_owner = self._task_terminal_owner(record)
                if terminal_owner != "cancel":
                    self.queue_manager.finish(record.task_id, failed=failed)
                active_workers = self._finish_task_ownership(record)
                self._observe(
                    "task.worker_finished",
                    record=record,
                    failed=failed,
                    active_workers=active_workers,
                )
                with self._task_cancellations_lock:
                    self._task_cancellations.pop(record.task_id, None)
            self._wake_event.set()

    def _handle_progress(
        self,
        record: TaskRecord,
        provider_event: ProviderEvent,
    ) -> None:
        if self._is_task_cancelled(record.task_id):
            return
        if provider_task_id := provider_event.data.get("provider_task_id"):
            record.provider_state["provider_task_id"] = str(provider_task_id)
        self._emit(
            record,
            EventType.TASK_PROGRESS,
            provider_event=provider_event,
        )

    def _emit(
        self,
        record: TaskRecord,
        event_type: EventType,
        *,
        provider_event: ProviderEvent | None = None,
        data: dict[str, Any] | None = None,
        artifacts=None,
        usage=None,
        error: ErrorInfo | None = None,
        _allow_cancelled: bool = False,
    ) -> None:
        if (
            event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
            and not _allow_cancelled
            and not self._claim_worker_terminal(record)
        ):
            return
        if (
            record.generation != self._generation
            or not self._accept_events
            or (not _allow_cancelled and self._is_task_cancelled(record.task_id))
        ):
            return
        now = datetime.now(timezone.utc)
        if record.first_event_at is None and event_type != EventType.TASK_STARTED:
            record.first_event_at = now
        record.sequence += 1
        completed_at = (
            now
            if event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
            else None
        )
        timing = TimingInfo(
            submitted_at=record.submitted_at,
            started_at=record.started_at,
            first_event_at=record.first_event_at,
            completed_at=completed_at,
            queue_seconds=(
                (record.started_at - record.submitted_at).total_seconds()
                if record.started_at
                else None
            ),
            total_seconds=(
                (completed_at - record.submitted_at).total_seconds()
                if completed_at
                else None
            ),
        )
        event = LLMEvent(
            event_type=event_type,
            task_id=record.task_id,
            request_id=record.request.request_id,
            trace_id=record.request.trace_id,
            reply_to=record.request.reply_to,
            route=record.request.route,
            operation=record.request.operation,
            sequence=record.sequence,
            attempt=record.attempt,
            data=provider_event.data if provider_event else (data or {}),
            artifacts=provider_event.artifacts if provider_event else (artifacts or []),
            usage=provider_event.usage if provider_event else usage,
            timing=timing,
            error=self._redact_error(error),
        )
        self._observe(
            "event.created",
            record=record,
            event_type=event.event_type,
            sequence=event.sequence,
            attempt=event.attempt,
            data_keys=sorted(event.data),
            artifact_count=len(event.artifacts),
            error=event.error.model_dump(mode="json") if event.error else None,
        )
        try:
            self._output_queue.put(event, timeout=1)
        except queue.Full:
            self.debug.emit(
                DebugEvent(
                    module="QUEUE",
                    code="QUEUE-002",
                    level="ERROR",
                    description="输出队列已满，事件无法写入",
                    task_id=record.task_id,
                    request_id=record.request.request_id,
                )
            )

    def _emit_cancelled(self, record: TaskRecord) -> None:
        cancellation = ErrorInfo(
            code="TASK-CANCELLED",
            module="TASK",
            message="The LLM task was cancelled.",
        )
        self._emit(
            record,
            EventType.TASK_FAILED,
            error=cancellation,
            _allow_cancelled=True,
        )

    def _is_task_cancelled(self, task_id: str) -> bool:
        with self._task_cancellations_lock:
            cancellation = self._task_cancellations.get(task_id)
            return cancellation is not None and cancellation.is_set()

    def _wait_for_retry_or_cancellation(self, task_id: str, delay: float) -> bool:
        with self._task_cancellations_lock:
            cancellation = self._task_cancellations.get(task_id)
        if cancellation is None:
            return False
        return cancellation.wait(delay)

    def _remove_input_task(self, task_id: str) -> TaskRecord | None:
        with self._input_queue.mutex:
            for index, record in enumerate(self._input_queue.queue):
                if record.task_id != task_id:
                    continue
                del self._input_queue.queue[index]
                self._input_queue.unfinished_tasks = max(
                    0, self._input_queue.unfinished_tasks - 1
                )
                self._input_queue.not_full.notify()
                return record
        return None

    def _drain_input(self) -> list[TaskRecord]:
        records: list[TaskRecord] = []
        while True:
            try:
                records.append(self._input_queue.get_nowait())
            except queue.Empty:
                return records

    def _clear_output(self) -> None:
        while True:
            try:
                self._output_queue.get_nowait()
            except queue.Empty:
                return

    def _snapshot_path(self) -> Path:
        path = Path(self.runtime_config.recovery_snapshot_path)
        if not path.is_absolute():
            path = self.config_store.config_dir.parent.parent.parent / path
        return path.resolve()

    def _write_recovery_snapshot(self, records: list[TaskRecord]) -> Path:
        path = self._snapshot_path()
        path.parent.mkdir(parents=True, exist_ok=True)
        payload = (
            json.dumps(
                {
                    "schema_version": "1.0",
                    "generation": self._generation,
                    "tasks": [record.model_dump(mode="json") for record in records],
                },
                ensure_ascii=False,
                indent=2,
            )
            + "\n"
        )
        temp_name: str | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "w",
                encoding="utf-8",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temp_name = handle.name
                handle.write(payload)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temp_name, path)
        finally:
            if temp_name:
                Path(temp_name).unlink(missing_ok=True)
        return path

    def _log_error(self, record: TaskRecord, error: ErrorInfo) -> None:
        self.debug.emit(
            DebugEvent(
                module=error.module,
                code=error.code,
                level="ERROR",
                description=error.message,
                task_id=record.task_id,
                request_id=record.request.request_id,
                trace_id=record.request.trace_id,
                channel_id=record.request.route.channel_id,
                model_id=record.request.route.model_id,
                retryable=error.retryable,
                details=error.details,
            )
        )

    @staticmethod
    def _redact_error(error: ErrorInfo | None) -> ErrorInfo | None:
        if error is None:
            return None
        message = redact(error.message, include_prompt_content=True)
        details = redact(error.details, include_prompt_content=True)
        return error.model_copy(
            update={
                "message": str(message),
                "details": details if isinstance(details, dict) else {},
            }
        )

    def _observe(
        self,
        stage: str,
        *,
        record: TaskRecord | None = None,
        **details: Any,
    ) -> None:
        observer = self._process_observer
        if observer is None:
            return
        payload: dict[str, Any] = {
            "timestamp": datetime.now(timezone.utc).isoformat(),
            "stage": stage,
            "thread": threading.current_thread().name,
            "generation": self._generation,
            "details": details,
        }
        if record is not None:
            payload.update(
                {
                    "task_id": record.task_id,
                    "request_id": record.request.request_id,
                    "trace_id": record.request.trace_id,
                    "channel_id": record.request.route.channel_id,
                    "model_id": record.request.route.model_id,
                    "operation": record.request.operation,
                }
            )
        try:
            observer(redact(payload, include_prompt_content=True))
        except Exception:
            return

    @staticmethod
    def _deduplicate(records: list[TaskRecord]) -> list[TaskRecord]:
        by_id: dict[str, TaskRecord] = {}
        for record in sorted(records, key=lambda item: item.submitted_at):
            by_id.setdefault(record.task_id, record)
        return list(by_id.values())
