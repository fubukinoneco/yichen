from __future__ import annotations

import json
import os
import queue
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

from core.shared.provider_observation import (
    ModelRequestCollector, capture_model_requests, current_model_request_collector,
)

from .artifacts import ArtifactManager, OwnedTemporaryOutput, own_temporary_outputs
from .config_store import ConfigStore
from .contracts import (
    ErrorInfo,
    EventType,
    LLMEvent,
    LLMRequest,
    Operation,
    TaskRecord,
    TaskStatus,
    TimingInfo,
    utc_now,
)
from .debug import DebugEvent, DebugLogger, redact
from .llm_manager import LLMManager, RouteKey, RouteSnapshot, _ChannelVersion, channel_revoked_error
from .llm_message_processor import LLMMessageProcessor, MessageProcessorError
from .local_deploy.llama_cpp import LocalLlamaPaths
from .local_deploy.sovits_contract import SovitsPaths
from .ocr.furnace import FurnaceOcrOwner
from .queue_manager import QueueManager
from .remote_call.base import (
    ProviderError, ProviderEvent, own_native_chat_stream, own_tool_continuation, private_design_preview_tools,
    private_model_invocation,
)
from .remote_call.providers.deepseek.continuation import DeepSeekToolContinuation
from .remote_call.http_transport import provider_request_timeout
from .retry import RetryDecision, classify_exception, retry_decision


@dataclass
class _TaskOwnership:
    generation: int
    capacity_owned: bool = True
    worker_slot_owned: bool = False
    executor_generation: int | None = None
    terminal_owner: str | None = None
    model_observation: ModelRequestCollector | None = None
    version: _ChannelVersion | None = None
    execution: CoreExecution | None = None
    cancellation_error: ErrorInfo | None = None


@dataclass(frozen=True, slots=True)
class CoreExecution:
    snapshot: RouteSnapshot
    deadline: float | None = None
    request_timeout: float | None = None
    private: bool = False
    still_authorized: Callable[[], bool] | None = None
    authorize_physical: Callable[[], bool] | None = None
    temporary_output: Callable[[OwnedTemporaryOutput], None] | None = None
    tool_continuation: DeepSeekToolContinuation | None = field(default=None, repr=False, compare=False)
    interactive_chat: bool = False
    approval_review: bool = False
    native_chat_stream: bool = False
    design_preview_tools: frozenset[str] = frozenset()


class LLMCoreInFlightError(RuntimeError):
    def __init__(self, active_tasks: int, generation: int) -> None:
        super().__init__("LLM Core maintenance cannot replace a generation with in-flight tasks")
        self.active_tasks = active_tasks
        self.generation = generation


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


def _private_response_limit(operation: Operation) -> int:
    if operation == Operation.EMBEDDING:
        return 128 << 20
    if operation in {Operation.IMAGE_GENERATION, Operation.VIDEO_GENERATION, Operation.TEXT_TO_SPEECH}:
        return 256 << 20
    return 32 << 20


class LLMCoreRuntime:
    def __init__(
        self,
        config_dir: str | Path | None = None,
        *,
        process_observer: Callable[[dict[str, Any]], None] | None = None,
        sovits_paths: SovitsPaths | None = None,
        local_llama_paths: LocalLlamaPaths | None = None,
        ocr_owner: FurnaceOcrOwner | None = None,
        channels_default_available: bool = False,
        channel_permit_root: Path | None = None,
    ) -> None:
        self._process_observer = process_observer
        self.sovits_paths = sovits_paths
        self.local_llama_paths = local_llama_paths
        self.ocr_owner = ocr_owner
        self.config_store = ConfigStore(config_dir, channels_default_available=channels_default_available,
                                        channel_permit_root=channel_permit_root)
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
        self._physical_lock = threading.Lock()
        self._physical_workers: set[str] = set()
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

    def refresh_channel_catalog(self) -> dict[str, Any]:
        """Publish definitions and revoke only withdrawn registrations, without a restart."""
        with self._lifecycle_lock:
            current = self.config_store.load_channels()
            self.manager.publish(current)
            self.channels_config = current
            self.queue_manager.update_limits(self.manager.channel_limits(include_reviewer=True))
            with self._worker_lock:
                active = tuple(self._task_ownership.items())
            for task_id, owner in active:
                if owner.version is not None and self.manager.live_channel(owner.version) is None:
                    self._cancel_current_generation(task_id, error=channel_revoked_error())
            self._wake_event.set()
            return {"action": "publish_channels", "status": "completed", "generation": self._generation}

    def capture_routes(self, routes: tuple[RouteKey, ...] | None = None, *, approval: bool = False) -> RouteSnapshot:
        if not self.config_store.channels_default_available:
            raise RuntimeError("route snapshots require the shared model owner")
        with self._lifecycle_lock:
            self.refresh_channel_catalog()
            return self.manager.capture_routes(routes, approval=approval)

    def native_chat_stream_authority(self, snapshot: RouteSnapshot, request: LLMRequest) -> Callable[[], bool] | None:
        """Admit only a route with the shared typed text/tool stream assembler."""
        if request.operation != Operation.CHAT or not request.stream:
            return None
        with self._lifecycle_lock:
            manager, generation = self.manager, self._generation
            try:
                version = manager.bound_channel(snapshot, request)
            except ProviderError:
                return None
            if not version.adapter.streams_tools:
                return None

        def still_authorized() -> bool:
            if generation != self._generation or manager.live_channel(version) is None:
                return False
            try:
                manager.require_registered_authority(version)
            except ProviderError:
                return False
            return generation == self._generation

        return still_authorized

    def task_active(self, task_id: str) -> bool:
        with self._worker_lock, self._physical_lock:
            return task_id in self._task_ownership or task_id in self._physical_workers

    def submit(self, request: LLMRequest | dict[str, Any], *, execution: CoreExecution | None = None) -> str:
        with self._lifecycle_lock:
            if execution is None and self.config_store.channels_default_available:
                execution = CoreExecution(self.capture_routes())
            return self._submit_current_generation(request, execution)

    def _submit_current_generation(self, request: LLMRequest | dict[str, Any], execution: CoreExecution | None) -> str:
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
        record.private_owner = execution is not None and execution.private
        self._observe(
            "request.prepared",
            record=record,
            stream=record.request.stream,
            metadata_keys=sorted(record.request.metadata),
        )
        version = None
        try:
            if execution is not None:
                version = self.manager.bound_channel(execution.snapshot, record.request)
                if self.manager.live_channel(version) is None:
                    raise ProviderError(channel_revoked_error())
                channel, model = self.manager.validate(record.request, version=version)
            else:
                channel, model = self.manager.validate(record.request)
        except ProviderError as exc:
            if execution is not None and execution.private:
                raise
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
                    generation=record.generation,
                    model_observation=current_model_request_collector(),
                    version=version,
                    execution=execution,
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
                    trace_id=None if record.private_owner else record.request.trace_id,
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

    def cancel(self, task_id: str, *, error: ErrorInfo | None = None) -> bool:
        """Cancel the logical wait; a dispatched worker owns its physical slot."""
        with self._lifecycle_lock:
            return self._cancel_current_generation(task_id, error=error)

    def _cancel_current_generation(self, task_id: str, *, error: ErrorInfo | None = None) -> bool:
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
                ownership.cancellation_error = error
                cancellation.set()
            retain_physical = ownership.version is not None
            was_running = False
            record = self._remove_input_task(task_id) if retain_physical else None
            if retain_physical and record is None:
                cancelled = self.queue_manager.cancel(task_id, retain_running=True)
                if cancelled is not None:
                    record, was_running = cancelled

        if not retain_physical:
            record = self._remove_input_task(task_id)
            if record is None:
                cancelled = self.queue_manager.cancel(task_id, before_running_release=self._retire_isolated_transport)
                if cancelled is not None:
                    record, was_running = cancelled
        worker_attached = False
        if record is not None:
            if was_running:
                worker_attached = self._detach_running_task(record, retain_capacity=retain_physical)
            self._emit_cancelled(record, error=error)
            if not (worker_attached and retain_physical):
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

    def _retire_isolated_transport(self, record: TaskRecord) -> None:
        try:
            self.manager.reconnect(record.request.route.channel_id)
        except Exception as exc:
            self._observe("task.cancel_transport_retire_failed", record=record,
                          exception_type=type(exc).__name__)

    def _release_task_capacity(
        self,
        record: TaskRecord,
        *,
        remove_ownership: bool,
    ) -> None:
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return
            if ownership.capacity_owned:
                ownership.capacity_owned = False
                self._capacity.release()
            if remove_ownership and ownership.executor_generation is None:
                self._task_ownership.pop(record.task_id, None)

    def _detach_running_task(self, record: TaskRecord, *, retain_capacity: bool = False) -> bool:
        retired_executor: ThreadPoolExecutor | None = None
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is None or ownership.generation != record.generation:
                return False
            if ownership.capacity_owned and not retain_capacity:
                ownership.capacity_owned = False
                self._capacity.release()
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
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            if ownership is not None and ownership.generation == record.generation:
                if ownership.worker_slot_owned:
                    ownership.worker_slot_owned = False
                    self._active_workers = max(0, self._active_workers - 1)
                if ownership.capacity_owned:
                    ownership.capacity_owned = False
                    # Release the old permit before an idle repair can swap
                    # in the next generation's semaphore.
                    self._capacity.release()
                self._task_ownership.pop(record.task_id, None)
            return self._active_workers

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
        # A bounded provider request can legitimately outlive the generic
        # blocked-worker threshold while still inside its total budget.
        stats = self.queue_manager.stats(
            blocked_after_seconds=max(
                self.runtime_config.blocked_task_seconds,
                self.runtime_config.retry.total_timeout_seconds or 0,
            )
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
            was_running = self._pause_when_idle(max_pending=new_config[0].input_queue_size)
            input_records = self._drain_input()
            try:
                records = self._deduplicate(input_records + [
                    record for record in self.queue_manager.snapshot()
                    if record.status == TaskStatus.QUEUED
                ])
                snapshot_path = self._write_recovery_snapshot(records)
            except Exception:
                for record in input_records:
                    self._input_queue.put_nowait(record)
                if was_running:
                    self._start_generation()
                raise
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

    def full_restart(self, *, require_idle: bool = False) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._observe("repair.full_restart.started")
            new_config = self.config_store.load_all()
            if require_idle or self.config_store.channels_default_available:
                was_running = self._pause_when_idle()
            else:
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
            local_llama_paths=self.local_llama_paths,
            ocr_owner=self.ocr_owner,
            shared_channel_store=self.config_store if self.config_store.channels_default_available else None,
        )
        self.queue_manager = QueueManager(self.manager.channel_limits(include_reviewer=self.config_store.channels_default_available))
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
        self._stop_event = threading.Event()
        self._wake_event = threading.Event()
        self._accept_events = True
        self._running = True
        self._coordinator = threading.Thread(
            target=self._coordinate,
            args=(self._stop_event, self._wake_event),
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
        with self._worker_lock:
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

    def _pause_when_idle(self, *, max_pending: int | None = None) -> bool:
        with self._worker_lock:
            if self.config_store.channels_default_available and self._task_ownership:
                raise LLMCoreInFlightError(len(self._task_ownership), self._generation)
            if self._active_workers:
                raise LLMCoreInFlightError(self._active_workers, self._generation)
            if max_pending is not None and sum(
                ownership.capacity_owned for ownership in self._task_ownership.values()
            ) > max_pending:
                raise RuntimeError(
                    "new input_queue_size is smaller than the tasks that must be restored"
                )
            was_running = self._running
            # This is the same lock that claims workers. No task can move
            # from queued to running once this generation is fenced.
            self._running = False
        if was_running:
            self._pause_generation()
        return was_running

    def _coordinate(self, stop_event: threading.Event, wake_event: threading.Event) -> None:
        while not stop_event.is_set():
            self._drain_input_to_channels(stop_event)
            dispatched: list[tuple[TaskRecord, int]] = []
            with self._worker_lock:
                if not self._running or stop_event.is_set():
                    return
                available = self.runtime_config.worker_threads - self._active_workers
                records = self.queue_manager.take_dispatchable(available)
                for record in records:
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
                    with self._physical_lock:
                        self._physical_workers.add(record.task_id)
                    work = executor.submit(self._run_task, record)
                    work.add_done_callback(lambda _, task_id=record.task_id: self._retire_physical_worker(task_id))
                    dispatched.append((record, self._active_workers))
            for record, active_workers in dispatched:
                self._observe(
                    "task.dispatched",
                    record=record,
                    active_workers=active_workers,
                    worker_limit=self.runtime_config.worker_threads,
                )
            if not records:
                wake_event.wait(self.runtime_config.coordinator_interval_seconds)
                wake_event.clear()

    def _retire_physical_worker(self, task_id: str) -> None:
        # Generation shutdown may discard logical ownership while the adapter
        # is still unwinding. This evidence survives until its Future exits.
        with self._physical_lock:
            self._physical_workers.discard(task_id)

    def _drain_input_to_channels(self, stop_event: threading.Event) -> None:
        input_queue, queue_manager = self._input_queue, self.queue_manager
        shared = self.config_store.channels_default_available
        while not stop_event.is_set():
            with self._worker_lock if shared else nullcontext():
                if not self._running or stop_event.is_set():
                    return
                try:
                    record = input_queue.get_nowait()
                except queue.Empty:
                    return
                if not shared and self._is_task_cancelled(record.task_id):
                    self._finish_handoff_cancellation(record)
                    continue
                queue_manager.enqueue(record)
                if not shared and self._is_task_cancelled(record.task_id):
                    cancelled = queue_manager.cancel(record.task_id)
                    if cancelled is not None and not cancelled[1]:
                        self._finish_handoff_cancellation(record)
                    continue
            self._observe(
                "task.channel_queued",
                record=record,
                channel_stats=queue_manager.stats(
                    blocked_after_seconds=self.runtime_config.blocked_task_seconds
                )["channels"].get(record.request.route.channel_id, {}),
            )

    def _finish_handoff_cancellation(self, record: TaskRecord) -> None:
        record.status = TaskStatus.CANCELLED
        self._emit_cancelled(record)
        self._release_task_capacity(record, remove_ownership=True)
        with self._task_cancellations_lock:
            self._task_cancellations.pop(record.task_id, None)

    def _run_task(self, record: TaskRecord) -> None:
        with self._worker_lock:
            ownership = self._task_ownership.get(record.task_id)
            collector = (ownership.model_observation if ownership is not None
                         and ownership.generation == record.generation else None)
        execution = ownership.execution if ownership is not None else None
        # This optional observation must not occupy slots in a configured
        # bounded queue used for ordinary stream events and terminal results.
        preview_tools = (execution.design_preview_tools if execution is not None and execution.interactive_chat
                         and record.request.operation is Operation.CHAT and record.request.stream
                         and not self._output_queue.maxsize else frozenset())
        with (capture_model_requests(collector),
              own_temporary_outputs(execution.temporary_output if execution else None),
              own_tool_continuation(execution.tool_continuation if execution else None),
              own_native_chat_stream(bool(execution and execution.native_chat_stream and not execution.private)),
              private_model_invocation(bool(execution and execution.private),
                                       approval_review=bool(execution and execution.approval_review),
                                       design_preview_tools=preview_tools)):
            self._run_task_with_transport(record, ownership)

    def _run_task_with_transport(self, record: TaskRecord, ownership: _TaskOwnership | None) -> None:
        failed = True
        manager = self.manager
        version = ownership.version if ownership is not None else None
        execution = ownership.execution if ownership is not None else None
        retry_settings = self.runtime_config.retry
        provider_deadline = (
            None
            if retry_settings.total_timeout_seconds is None
            else time.monotonic() + retry_settings.total_timeout_seconds
        )
        if execution is not None and execution.deadline is not None:
            provider_deadline = (execution.deadline if execution.private else
                                 min(provider_deadline or float("inf"), execution.deadline))
        approval_deadline = (
            execution.deadline
            if execution is not None and execution.private and execution.approval_review and not record.request.stream
            else None
        )

        def abandoned() -> bool:
            return (
                record.generation != self._generation
                or not self._accept_events
                or self._is_task_cancelled(record.task_id)
            )

        def require_authority() -> None:
            if version is not None and manager.live_channel(version) is None:
                raise ProviderError(channel_revoked_error())
            if execution is not None and execution.still_authorized is not None and not execution.still_authorized():
                raise ProviderError(ErrorInfo(code="furnace.authority_revoked", module="FURNACE",
                    message="The original execution authority was withdrawn."))

        def before_provider() -> None:
            require_authority()
            if execution is not None and execution.authorize_physical is not None and not execution.authorize_physical():
                raise ProviderError(ErrorInfo(code="furnace.authority_revoked", module="FURNACE",
                    message="The original execution did not authorize a physical attempt."))
            require_authority()
            if version is not None:
                manager.require_registered_authority(version)
            if abandoned():
                raise ProviderError(ErrorInfo(code="TASK-CANCELLED", module="TASK", message="The task was cancelled."))
            if provider_deadline is not None and time.monotonic() >= provider_deadline:
                raise ProviderError(ErrorInfo(code="QUEUE-003", module="QUEUE",
                    message="The task exceeded its deadline before physical dispatch."))
            if record.attempt == 1:
                record.started_at = utc_now()
                self._emit(record, EventType.TASK_STARTED)
            if record.request.stream:
                self._emit(record, EventType.STREAM_STARTED)
            self._observe("provider.call_started", record=record, attempt=record.attempt, stream=record.request.stream)

        extra = {} if version is None else {"version": version, "before_call": before_provider}

        try:
            if abandoned():
                return
            self._observe("task.worker_started", record=record)
            if version is None:
                self._emit(record, EventType.TASK_STARTED)
            while True:
                if abandoned():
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
                    if version is None:
                        self._observe("provider.call_started", record=record,
                                      attempt=record.attempt, stream=record.request.stream)
                    with provider_request_timeout(
                        remaining_timeout if approval_deadline is None else None,
                        cancellation_check=abandoned,
                        owner_read_deadline=bool(execution and execution.private),
                        owner_io_timeout=execution.request_timeout if execution is not None else None,
                        owner_response_limit=_private_response_limit(record.request.operation) if record.private_owner else None,
                        classify_context_rejection=bool(execution and execution.private and execution.interactive_chat
                                                        and record.request.operation is Operation.CHAT),
                        approval_deadline=approval_deadline,
                    ):
                        if record.request.stream:
                            if version is None:
                                self._emit(record, EventType.STREAM_STARTED)
                            completed = None
                            events = manager.stream(record.request, cancelled=abandoned, **extra)
                            try:
                                for provider_event in events:
                                    if abandoned():
                                        return
                                    require_authority()
                                    if provider_event.kind in {"delta", "item_added"}:
                                        emitted_stream_content = True
                                        self._emit(record, EventType.STREAM_DELTA if provider_event.kind == "delta"
                                                   else EventType.STREAM_ITEM_ADDED, provider_event=provider_event)
                                    elif provider_event.kind == "design_preview" and private_design_preview_tools():
                                        self._emit(record, EventType.STREAM_DELTA, data=provider_event.data)
                                    elif provider_event.kind == "progress":
                                        self._handle_progress(record, provider_event)
                                    elif provider_event.kind == "completed":
                                        completed = provider_event
                            finally:
                                close_events = getattr(events, "close", None)
                                if close_events is not None:
                                    close_events()
                            require_authority()
                            if completed is None and execution is not None and execution.private:
                                raise ProviderError(ErrorInfo(code="REMOTE-006", module="REMOTE",
                                    message="The provider stream had no terminal result."))
                            self._emit(record, EventType.TASK_COMPLETED, provider_event=completed)
                        else:
                            result = manager.execute(
                                record.request,
                                progress=lambda event: self._handle_progress(record, event),
                                resume_state=record.provider_state,
                                cancelled=abandoned,
                                **extra,
                            )
                            if abandoned():
                                return
                            require_authority()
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
                    if abandoned():
                        return
                    decision = retry_decision(
                        exc.error,
                        record.attempt,
                        retry_settings,
                        retry_after=exc.retry_after,
                    )
                    decision = _retry_within_deadline(decision, provider_deadline)
                    if execution is not None and execution.private:
                        decision = RetryDecision(retry=False, delay_seconds=0.0, reconnect=False)
                    self._observe(
                        "provider.call_failed",
                        record=record,
                        attempt=record.attempt,
                        error=self._event_error(record, exc.error).model_dump(mode="json"),
                        retry=decision.retry,
                        retry_delay_seconds=decision.delay_seconds,
                        reconnect=decision.reconnect,
                    )
                    if not decision.retry:
                        self._log_error(record, exc.error)
                        self._emit(record, EventType.TASK_FAILED, error=exc.error)
                        return
                    error = exc.error
                except Exception as exc:
                    if abandoned():
                        return
                    error = classify_exception(exc)
                    decision = retry_decision(
                        error,
                        record.attempt,
                        retry_settings,
                    )
                    decision = _retry_within_deadline(decision, provider_deadline)
                    if execution is not None and execution.private:
                        decision = RetryDecision(retry=False, delay_seconds=0.0, reconnect=False)
                    self._observe(
                        "provider.call_failed",
                        record=record,
                        attempt=record.attempt,
                        error=self._event_error(record, error).model_dump(mode="json"),
                        retry=decision.retry,
                        retry_delay_seconds=decision.delay_seconds,
                        reconnect=decision.reconnect,
                    )
                    if not decision.retry:
                        self._log_error(record, error)
                        self._emit(record, EventType.TASK_FAILED, error=error)
                        return
                # Only ordinary, retryable failures reach this phase. Rebuilding
                # a transport is fallible and does not constitute a new attempt.
                if abandoned():
                    return
                if record.request.stream and emitted_stream_content:
                    self._emit(
                        record,
                        EventType.STREAM_RESET,
                        data={"reason": self._event_error(record, error).message},
                    )
                try:
                    if abandoned():
                        return
                    if decision.reconnect:
                        if version is not None:
                            version.adapter.reconnect()
                        else:
                            manager.reconnect(record.request.route.channel_id)
                    delay = decision.delay_seconds
                    if provider_deadline is not None:
                        delay = min(delay, max(0.0, provider_deadline - time.monotonic()))
                    if abandoned() or self._wait_for_retry_or_cancellation(record.task_id, delay):
                        return
                except Exception as retry_error:
                    if abandoned():
                        return
                    # Transport constructors can include credentials or URLs in
                    # their exception text. Keep the terminal diagnostic bounded.
                    failure = ErrorInfo(code="REMOTE-005", module="REMOTE",
                                        message="The provider connection could not be restored.")
                    self._observe("provider.retry_failed", record=record, attempt=record.attempt,
                                  exception_type=type(retry_error).__name__)
                    self._emit(record, EventType.TASK_FAILED, error=failure)
                    # A full or unavailable diagnostics disk cannot own completion.
                    try:
                        self._log_error(record, failure)
                    except OSError:
                        self._observe("provider.retry_log_unavailable", record=record)
                    return
                if provider_deadline is not None and time.monotonic() >= provider_deadline:
                    continue
                record.attempt += 1
        finally:
            if record.generation == self._generation:
                terminal_owner = self._task_terminal_owner(record)
                if terminal_owner != "cancel" or version is not None:
                    self.queue_manager.finish(record.task_id, failed=failed, cancelled=terminal_owner == "cancel")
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
            error=None if error is None else self._event_error(record, error, private_receipt=event_type == EventType.TASK_FAILED),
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

    def _emit_cancelled(self, record: TaskRecord, *, error: ErrorInfo | None = None) -> None:
        with self._worker_lock:
            owner = self._task_ownership.get(record.task_id)
            if owner is not None and owner.model_observation is not None and owner.executor_generation is not None:
                owner.model_observation.mark_partial()
        cancellation = error or ErrorInfo(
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
        original = error.details
        error = self._event_error(record, error)
        details = dict(error.details)
        if record.private_owner:
            # Keep transport diagnosis local; the private receipt stays redacted.
            if error.code in ("REMOTE-006", "furnace.result_unknown"):
                stage = original.get("diagnostic_response_stage")
                if stage in ("http_json_decode", "chat_response_shape", "chat_tool_shape", "chat_tool_arguments",
                             "event_stream_capacity", "event_stream_shape"):
                    details["response_stage"] = stage
                if stage == "chat_tool_arguments":
                    finish = ("length" if original.get("diagnostic_provider_finish_length") is True
                              else original.get("diagnostic_provider_finish_reason"))
                    if finish in ("length", "tool_calls", "stop", "content_filter", "insufficient_system_resource"):
                        details["finish_reason"] = finish
                    failure = original.get("diagnostic_argument_failure")
                    if failure in ("unterminated_string", "trailing_data", "invalid_property", "expected_separator",
                                   "invalid_escape", "unescaped_control", "missing_value", "invalid_json",
                                   "duplicate_key", "nonfinite_number", "nesting_limit", "not_object"):
                        details["argument_failure"] = failure
                    position = original.get("position")
                    if type(position) is int and 0 <= position <= 1024 * 1024:
                        details["argument_char_offset"] = position
                    length = original.get("diagnostic_argument_chars")
                    if type(length) is int and 0 <= length <= 1024 * 1024:
                        details["argument_chars"] = length
                    if record.request.parameters.max_tokens is not None:
                        details["max_tokens_requested"] = record.request.parameters.max_tokens
                    details["stream_requested"] = record.request.stream
                    parallel = record.request.parameters.provider_options.get("parallel_tool_calls")
                    if type(parallel) is bool:
                        details["parallel_tool_calls_requested"] = parallel
            if error.code == "QUEUE-003":
                if original.get("timeout_subtype") in ("pool", "stream_idle"):
                    details["timeout_subtype"] = original["timeout_subtype"]
                phase = original.get("diagnostic_provider_phase")
                if phase in ("stream_waiting_output", "stream_after_output"):
                    details["provider_phase"] = phase
            status = original.get("diagnostic_http_status")
            if type(status) is int and 100 <= status <= 599:
                details["status_code"] = status
        self.debug.emit(
            DebugEvent(
                module=error.module,
                code=error.code,
                level="ERROR",
                description=error.message,
                task_id=record.task_id,
                request_id=record.request.request_id,
                trace_id=None if record.private_owner else record.request.trace_id,
                channel_id=record.request.route.channel_id,
                model_id=record.request.route.model_id,
                retryable=error.retryable,
                details=details,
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

    def _event_error(self, record: TaskRecord, error: ErrorInfo, *, private_receipt: bool = False) -> ErrorInfo:
        if record.private_owner:
            details = {name: value for name, value in error.details.items()
                       if (name == "status_code" and type(value) is int and 100 <= value <= 599)
                       or (name == "timeout_subtype" and value in ("total_budget", "read", "write", "connect"))}
            if (private_receipt and record.request.metadata.get("furnace_interactive_native_tools") is True
                    and error.code == "REMOTE-006" and error.module == "REMOTE"
                    and error.details.get("diagnostic_response_stage") == "chat_tool_arguments"):
                # Share only the parser's classification, never the arguments or position.
                details["tool_arguments_rejected"] = True
                if (error.details.get("diagnostic_provider_finish_reason") == "length"
                        or error.details.get("diagnostic_provider_finish_length") is True):
                    details["tool_arguments_truncated"] = True
            if (private_receipt and record.request.operation is Operation.OCR
                    and error.details.get("worker_dispatch_state") in {"not_started", "started", "unknown"}):
                details["worker_dispatch_state"] = error.details["worker_dispatch_state"]
            return error.model_copy(update={"message": "The model owner could not complete the invocation.",
                                            "details": details, "retryable": False})
        return self._redact_error(error) or error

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
                    "trace_id": None if record.private_owner else record.request.trace_id,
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
