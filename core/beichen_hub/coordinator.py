from __future__ import annotations

from .speech_delivery import is_speech_delivery_feedback

import threading
import time
from collections import deque
from collections.abc import Callable, Iterable, Mapping
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass, replace
from functools import partial
from itertools import islice
from typing import TYPE_CHECKING, Any
from uuid import uuid4

from core.llm_core.remote_call.providers.deepseek.continuation import DeepSeekToolContinuation

from .bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from . import errors as hub_error_codes
from .confirmation_policy import ConfirmationPolicy
from .contracts import (
    ActorKind,
    ConfirmationAuthorization,
    EventType,
    HubResponse,
    HubResponseItem,
    HubResponseKind,
    HubRunPhase,
    HubRunStatus,
    InboundEvent,
    InvocationId,
    ModelFailureDiagnostic,
    ResponseConfirmationRequestItem,
    ResponseErrorItem,
    ResponseInputRequestItem,
    RunDirective,
    RunDirectiveKind,
    RunId,
    SubmissionResult,
)
from .errors import (
    HUB_AGENT_ACTIVE_TIME_EXCEEDED,
    HUB_AGENT_MODEL_BUDGET_EXCEEDED,
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_AGENT_TOOL_BUDGET_EXCEEDED,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
    HUB_AGENT_TOOL_LOOP_STALLED,
    HUB_AGENT_TRANSCRIPT_LIMIT,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CONFIRMATION_ACTOR_DENIED,
    HUB_INPUT_QUEUE_FULL,
    HUB_INTERACTION_MODEL_UNAVAILABLE,
    HUB_LLM_INVOCATION_TIMEOUT,
    HUB_PROCESSOR_FAILED,
    HUB_RUNTIME_NOT_RUNNING,
    HUB_SHUTDOWN_CANCELLED,
    HUB_WORK_THREAD_NOT_FOUND,
    HUB_WORK_THREAD_LEDGER_NOT_READY,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from .diagnostic_evidence import collect_safe_exception_evidence
from .conversation_context import native_dialogue_scope
from .formal_task_scheduling import (
    FormalTaskReference,
    FormalTaskSchedulingRepository,
    InMemoryFormalTaskSchedulingRepository,
)
from .information_control import LegacyInboundEventAdapter
from .processor import (
    RunModelSnapshot,
    capture_run_model_scope,
    RunCancelledError,
    RunContext,
    RunProcessor,
    RunSafeBoundaryRequested,
)
from .run_repository import (
    ManagedChildRunRepositoryExtension,
    RunRecord,
    RunRepository,
    TerminalResponseIntent,
    TerminalResponseIntentWriterExtension,
    is_native_default_run,
)
from .contracts.managed_child import ManagedChildBinding
from .capabilities.provider import GovernanceCallerBinding
from .managed_child import terminal_receipt_for_record
from .runtime_config import (
    BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT,
    HubRuntimeConfig,
)

if TYPE_CHECKING:
    from .information_control import InformationControlService
    from .logical_work_thread import LogicalWorkThreadService
    from .xingshi_graph.recorder import XingshiRecorder


ResponsePublisher = Callable[
    [
        RunId,
        InboundEvent,
        HubResponseKind,
        list[HubResponseItem],
        Mapping[str, Any] | None,
        str | None,
    ],
    HubResponse | None,
]
ProcessObserver = Callable[[dict[str, Any]], None]


_ADMIN_CHECK_SUFFIX = (
    "如果超过一定时间没能回复，请联系我的管理员为我进行检查。"
)
_LIMIT_ERROR_CODES = {
    HUB_AGENT_ACTIVE_TIME_EXCEEDED,
    HUB_AGENT_MODEL_BUDGET_EXCEEDED,
    HUB_AGENT_TOOL_BUDGET_EXCEEDED,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
    HUB_AGENT_TRANSCRIPT_LIMIT,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_LLM_INVOCATION_TIMEOUT,
}
_MODEL_ERROR_CODES = {
    HUB_AGENT_MODEL_FAILED,
}
_PROTOCOL_ERROR_CODES = {
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_PROCESSOR_FAILED,
}
_MAX_PERSONALITY_WORKERS = 32


def _requires_logical_work_thread(event: InboundEvent) -> bool:
    # Interaction responses resume an existing model Run and therefore still
    # need its ledger even though the response event itself has no execution
    # block.  Other execution-less events are record/control work only.
    return (
        event.execution is not None
        or event.event_type == EventType.INTERACTION_RESPONSE
    )


def _private_task_feedback(event: InboundEvent) -> bool:
    # This only restricts handoff. A callback marker never grants a route.
    return event.reply_target is None and event.metadata.get("beichen_agent_task_feedback") is True


@dataclass(frozen=True, slots=True)
class _WorkItem:
    run_id: RunId
    scheduling_key: str
    generation: int
    lease_id: str
    root_event: InboundEvent
    not_before_monotonic: float = 0.0
    model_snapshot: RunModelSnapshot | None = None


def _public_error_message(code: str, fallback: str) -> str:
    if code == HUB_INTERACTION_MODEL_UNAVAILABLE:
        return "重启后无法核实原来的模型配置，这次答复没有继续执行。请确认配置后重新提出请求。"
    if code == HUB_AGENT_TOOL_LOOP_STALLED:
        return (
            "工具反复返回相同结果或遇到同一阻碍，我已停止本次执行，"
            "任务尚未完成。"
        )
    if code == HUB_LLM_INVOCATION_TIMEOUT:
        base = (
            "我的模型调用超时了；为避免继续占用同一模型通道，"
            "我已经保存这次运行的断点，不会直接重复调用。"
        )
    elif code in _LIMIT_ERROR_CODES:
        base = (
            "我的执行触发了运行限制；断点和诊断事项已经保存，"
            "后续恢复时会沿用同一份运行证据。"
        )
    elif code in _MODEL_ERROR_CODES:
        base = (
            "我的模型调用没有正常完成；调用记录和恢复断点已经保存。"
        )
    elif code in _PROTOCOL_ERROR_CODES:
        base = (
            "我的执行流程返回了异常结果；这次运行的证据已经保存。"
        )
    elif code == HUB_CONFIRMATION_ACTOR_DENIED:
        base = "这次确认没有通过授权，我暂时不能继续执行。"
    else:
        base = (
            "我的执行出问题了；这次运行的断点和诊断证据已经保存。"
        )
    if _ADMIN_CHECK_SUFFIX in base:
        return base
    return f"{base}{_ADMIN_CHECK_SUFFIX}"

def scheduling_key_for_event(
    event: InboundEvent,
    adapter: LegacyInboundEventAdapter | None = None,
) -> str:
    return (adapter or LegacyInboundEventAdapter()).channel_path(event).path_key


class RunCoordinator:
    def __init__(
        self,
        *,
        generation: int,
        config: HubRuntimeConfig,
        repository: RunRepository,
        processor: RunProcessor,
        confirmation_policy: ConfirmationPolicy,
        publish_response: ResponsePublisher,
        observer: ProcessObserver | None = None,
        recorder: XingshiRecorder | None = None,
        terminal_run_observer: Callable[[str], None] | None = None,
        personality_capacity_provider: Callable[[], int | None] | None = None,
        information_control: InformationControlService | None = None,
        logical_work_threads: LogicalWorkThreadService | None = None,
        resume_runnable: bool = True,
        effects_gate: BootstrapEffectsGate | None = None,
        bootstrap_progress: BootstrapProgressSink | None = None,
        information_adapter: LegacyInboundEventAdapter | None = None,
        formal_task_scheduling: FormalTaskSchedulingRepository | None = None,
        execution_ready: Callable[[InboundEvent, str], bool] | None = None,
        capture_model_snapshot: Callable[[], RunModelSnapshot] | None = None,
    ) -> None:
        self.generation = generation
        self._config = config
        self._repository = repository
        self._processor = processor
        self._confirmation_policy = confirmation_policy
        self._publish_response = publish_response
        self._observer = observer
        self._recorder = recorder
        self._terminal_run_observer = terminal_run_observer
        self._personality_capacity_provider = personality_capacity_provider
        self._information_control = information_control
        self._logical_work_threads = logical_work_threads
        self._resume_runnable = bool(resume_runnable)
        self._execution_ready = execution_ready
        self._capture_model_snapshot = capture_model_snapshot
        self._admitted_models: dict[RunId, RunModelSnapshot] = {}
        self._effects_gate = effects_gate
        self._bootstrap_progress = bootstrap_progress
        self._information_adapter = information_adapter or LegacyInboundEventAdapter()
        self._formal_task_scheduling = (
            formal_task_scheduling or InMemoryFormalTaskSchedulingRepository()
        )

        self._condition = threading.Condition(threading.RLock())
        self._queues: dict[str, deque[_WorkItem]] = {}
        self._session_order: deque[str] = deque()
        self._active_sessions: set[str] = set()
        self._active_runs: dict[RunId, str] = {}
        self._active_order: deque[RunId] = deque()
        self._requested_formal_tasks: dict[RunId, set[FormalTaskReference]] = {}
        self._admitted_formal_tasks: dict[RunId, FormalTaskReference] = {}
        self._pending_formal_tasks: dict[FormalTaskReference, set[RunId]] = {}
        self._capacity_used = 0
        self._personality_switching = False
        self._accepting = False
        self._effects_active = effects_gate is None
        self._stopping = False
        self._generation_active = False
        self._scheduler: threading.Thread | None = None
        self._executor: ThreadPoolExecutor | None = None

    @property
    def accepting(self) -> bool:
        with self._condition:
            return self._accepting

    @property
    def queued_count(self) -> int:
        with self._condition:
            return sum(len(items) for items in self._queues.values())

    @property
    def active_count(self) -> int:
        with self._condition:
            return len(self._active_runs)

    def inspect_quiescent_admission_inventory(self, reader: Callable[..., Any], *,reader_receives_active_ids:bool=False) -> Any:
        """Keep the original producer fence across a bounded local inventory read."""
        with self._condition:
            if self._stopping:
                raise ValueError("admission inventory is interrupted")
            result=reader(frozenset(self._active_runs)) if reader_receives_active_ids else reader()
            inspected=result.unsettled_run_ids if reader_receives_active_ids else (entry.record.state.run_id for entry in result)
            if any(run_id in self._active_runs for run_id in inspected):
                raise ValueError("admission inventory producer is active")
            return result

    def start(self) -> None:
        with self._condition:
            if self._generation_active:
                return
            self._executor = ThreadPoolExecutor(
                max_workers=max(
                    self._config.worker_threads,
                    _MAX_PERSONALITY_WORKERS,
                ),
                thread_name_prefix=f"beichen-run-{self.generation}",
            )
            self._advance_bootstrap("runtime.coordinator.recover.begin")
            self._accepting = self._effects_gate is None
            self._effects_active = self._effects_gate is None
            self._stopping = False
            self._generation_active = True
            recovered_records = (
                self._repository.recover_runnable()
                if self._resume_runnable
                else ()
            )
            for record in recovered_records:
                self._load_formal_scheduling_locked(record.state.run_id)
                if (
                    self._logical_work_threads is not None
                    and _requires_logical_work_thread(record.trigger_event)
                ):
                    self._logical_work_threads.bind_run(record.state.run_id)
                if record.recovered_from_crash:
                    self._observe(
                        {
                            "event": "run.crash_recovered",
                            "run_id": record.state.run_id,
                            "revision": record.state.revision,
                        }
                    )
                    if self._recorder is not None:
                        self._recorder.record_process_event(
                            {
                                "event": "run.crash_recovered",
                                "run_id": record.state.run_id,
                                "revision": record.state.revision,
                                "generation": self.generation,
                            }
                        )
                work = _WorkItem(
                    run_id=record.state.run_id,
                    scheduling_key=record.scheduling_key,
                    generation=self.generation,
                    lease_id=uuid4().hex,
                    root_event=record.root_event,
                    model_snapshot=RunModelSnapshot(None, None, None) if self._capture_model_snapshot is not None else None,
                )
                queue = self._queues.setdefault(
                    record.scheduling_key,
                    deque(),
                )
                was_empty = not queue
                queue.append(work)
                if was_empty:
                    self._session_order.append(record.scheduling_key)
                self._capacity_used += 1
                self._track_formal_pending_locked(record.state.run_id)
            self._prioritize_direct_sessions_locked()
            self._advance_bootstrap(
                "runtime.coordinator.recover.complete",
                detail={"queued_count": self._capacity_used},
            )
            self._scheduler = threading.Thread(
                target=self._scheduler_loop,
                name=f"beichen-coordinator-{self.generation}",
                daemon=True,
            )
            self._scheduler.start()

    def activate_effects(self) -> None:
        if self._effects_gate is not None:
            self._effects_gate.require_open()
        with self._condition:
            if not self._generation_active or self._stopping:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub coordinator cannot activate effects.",
                    retryable=True,
                )
            self._effects_active = True
            self._condition.notify_all()
        self._advance_bootstrap("runtime.coordinator.effects_active")

    def notify_execution_readiness(self) -> None:
        with self._condition:
            self._condition.notify_all()

    def enable_ingress(self) -> None:
        with self._condition:
            if (
                not self._generation_active
                or self._stopping
                or not self._effects_active
            ):
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub coordinator cannot accept events.",
                    retryable=True,
                )
            self._accepting = True
            self._condition.notify_all()
        self._advance_bootstrap("runtime.coordinator.ingress_enabled")

    def begin_personality_model_switch(self, *, timeout_seconds: float) -> None:
        if timeout_seconds <= 0:
            raise ValueError("personality model switch timeout must be positive")
        deadline = time.monotonic() + timeout_seconds
        with self._condition:
            if not self._generation_active or self._stopping:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub cannot switch its personality model while stopped.",
                    retryable=True,
                )
            if self._personality_switching:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "A personality model switch is already in progress.",
                    retryable=True,
                )
            self._personality_switching = True
            self._condition.notify_all()
            while self._active_runs:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self._personality_switching = False
                    self._condition.notify_all()
                    raise TimeoutError(
                        "active personality invocations did not drain before switch"
                    )
                self._condition.wait(timeout=remaining)

    def finish_personality_model_switch(self) -> None:
        with self._condition:
            self._personality_switching = False
            self._condition.notify_all()

    def submit(
        self,
        event: InboundEvent,
        *,
        on_accepted: Callable[[SubmissionResult], None] | None = None,
        continuation_source_run_id: RunId | None = None,
        trusted_formal_task: FormalTaskReference | None = None,
        trusted_managed_child: ManagedChildBinding | None = None,
        trusted_workbench_feedback=None,
        admitted_model_snapshot: RunModelSnapshot | None = None,
    ) -> SubmissionResult:
        # Selector/settings reads can take the personality switch lock. Never
        # hold the scheduler condition while taking that lock (switch drains Runs).
        candidate = admitted_model_snapshot
        if event.event_type == EventType.INTERACTION_RESPONSE:
            # A response cannot supply its own model. The Runtime prepares cold waits before taking its lock.
            candidate = None
        elif (candidate is None and self._capture_model_snapshot is not None and event.execution is not None
                and trusted_managed_child is None):
            candidate = self._capture_model_snapshot()
        with self._condition:
            if not self._accepting:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub is not accepting events.",
                    retryable=True,
                )
            if trusted_formal_task is not None and (
                event.source.metadata.get("formal_run_id")
                != trusted_formal_task.formal_run_id
                or event.source.metadata.get("formal_job_id")
                != trusted_formal_task.job_id
            ):
                raise ValueError("formal scheduling admission does not match its event")
            if trusted_managed_child is not None:
                parent = self._repository.get(trusted_managed_child.parent_run_id)
                if (
                    trusted_formal_task is not None
                    or trusted_managed_child.admitted_generation != self.generation
                    or parent.state.run_id not in self._active_runs
                    or parent.state.status != HubRunStatus.RUNNING
                    or parent.execution_generation != self.generation
                    or event.source != parent.root_event.source
                    or event.actor != parent.root_event.actor
                    or event.session != parent.root_event.session
                    or event.execution != parent.root_event.execution
                    or event.reply_target is not None
                    or not isinstance(self._repository, ManagedChildRunRepositoryExtension)
                ):
                    raise ValueError("managed child admission does not match its active parent")

            if trusted_workbench_feedback is not None:
                from .agent_tasks.feedback_admission import _WorkbenchFeedbackAdmissionCheck
                if (type(trusted_workbench_feedback) is not _WorkbenchFeedbackAdmissionCheck
                        or trusted_formal_task is not None or trusted_managed_child is not None
                        or continuation_source_run_id!=trusted_workbench_feedback.owner_run_id):
                    raise ValueError("workbench feedback admission does not match its original owner")
            duplicate = self._repository.find_by_deduplication_key(
                event.deduplication_key
            )
            if duplicate is not None:
                if trusted_workbench_feedback is not None:
                    self._repository.register_workbench_feedback_event(event,normalized_information=None,
                        scheduling_key=trusted_workbench_feedback.owner_path.path_key,confirmation_policy=self._confirmation_policy,
                        check=trusted_workbench_feedback)
                if trusted_managed_child is not None and duplicate.managed_child_binding != trusted_managed_child:
                    raise ValueError("managed child duplicate has a different durable binding")
                if trusted_formal_task is not None:
                    self._formal_task_scheduling.record_admission(
                        duplicate.state.run_id, trusted_formal_task
                    )
                    self._load_formal_scheduling_locked(duplicate.state.run_id)
                    # A validated retry can fill an admission interrupted by a crash.
                    # Only work still owned by this coordinator may hold its parent.
                    if duplicate.state.run_id in self._active_runs or any(
                        work.run_id == duplicate.state.run_id
                        for work in self._queues.get(duplicate.scheduling_key, ())
                    ):
                        self._track_formal_pending_locked(duplicate.state.run_id)
                        self._condition.notify_all()
                    else:
                        self._requested_formal_tasks.pop(duplicate.state.run_id, None)
                        self._admitted_formal_tasks.pop(duplicate.state.run_id, None)
                submission_stage = "submission.duplicate.logical_thread_bind"
                try:
                    self._bind_or_inherit_logical_work_thread(
                        event,
                        duplicate.state.run_id,
                        continuation_source_run_id=continuation_source_run_id,
                    )
                    duplicate_result = SubmissionResult(
                        event_id=event.event_id,
                        run_id=duplicate.state.run_id,
                        accepted=True,
                        duplicate=True,
                        current_status=duplicate.state.status,
                    )
                    if self._recorder is not None:
                        submission_stage = "submission.duplicate.record_submission"
                        self._recorder.record_submission(
                            event,
                            duplicate_result,
                        )
                    if on_accepted is not None:
                        submission_stage = "submission.duplicate.on_accepted"
                        on_accepted(duplicate_result)
                except Exception as exc:
                    self._record_submission_failure(
                        exc, event=event, run_id=duplicate.state.run_id,
                        stage=submission_stage,
                    )
                    raise
                return duplicate_result

            if self._capacity_used >= self._config.input_queue_size:
                raise HubRuntimeError(
                    HUB_INPUT_QUEUE_FULL,
                    "Beichen Hub input capacity is full.",
                    retryable=True,
                )
            if candidate is not None:
                self._check_model_capacity_locked()
            normalized_information = self._information_adapter.adapt(event)
            if trusted_workbench_feedback is not None:
                normalized_information=normalized_information.model_copy(update={"path":trusted_workbench_feedback.owner_path})
            register_normalized = getattr(
                self._repository,
                "register_normalized_event",
                None,
            )
            if trusted_workbench_feedback is not None:
                result=self._repository.register_workbench_feedback_event(event,normalized_information=normalized_information,
                    scheduling_key=normalized_information.path.path_key,confirmation_policy=self._confirmation_policy,
                    check=trusted_workbench_feedback)
            elif trusted_managed_child is not None:
                result = self._repository.register_managed_child_event(
                    event,
                    scheduling_key=trusted_managed_child.correlation_id,
                    confirmation_policy=self._confirmation_policy,
                    binding=trusted_managed_child,
                )
            elif callable(register_normalized):
                result = register_normalized(
                    event,
                    normalized_information=normalized_information,
                    scheduling_key=normalized_information.path.path_key,
                    confirmation_policy=self._confirmation_policy,
                )
            else:
                result = self._repository.register_event(
                    event,
                    scheduling_key=normalized_information.path.path_key,
                    confirmation_policy=self._confirmation_policy,
                )
            feedback_binding_pending=False
            if self._capture_model_snapshot is not None and result.scheduled:
                if trusted_managed_child is not None:
                    candidate = self._admitted_models.get(trusted_managed_child.parent_run_id) or RunModelSnapshot(None, None, None)
                elif event.event_type == EventType.INTERACTION_RESPONSE:
                    candidate = self._admitted_models.get(result.run_id) or RunModelSnapshot(None, None, None)
                if candidate is not None:
                    if event.event_type != EventType.INTERACTION_RESPONSE:
                        # Ordinary conversations may share routes, never their provider tool continuation.
                        if (event.event_type == EventType.MESSAGE and trusted_managed_child is None
                                and trusted_formal_task is None and candidate.routes is not None
                                and candidate.primary and candidate.primary.get("enabled", True)):
                            candidate = replace(candidate, tool_continuation=DeepSeekToolContinuation())
                        elif candidate.tool_continuation is not None:
                            candidate = replace(candidate, tool_continuation=None)
                    self._admitted_models[result.run_id] = candidate
            def enqueue_registered_work():
                record=self._repository.get(result.run_id)
                self._observe({"event":"run.activity_changed"})
                work=_WorkItem(run_id=result.run_id,scheduling_key=record.scheduling_key,
                    generation=self.generation,lease_id=uuid4().hex,root_event=record.root_event,
                    model_snapshot=candidate)
                queue=self._queues.setdefault(record.scheduling_key,deque())
                was_empty=not queue
                queue.append(work)
                if was_empty:self._session_order.append(record.scheduling_key)
                if event.direct_user_interaction:self._prioritize_direct_sessions_locked()
                self._capacity_used+=1
                self._track_formal_pending_locked(result.run_id)
            submission_stage = "submission.new.scheduling_admission"
            try:
                if result.scheduled:
                    if trusted_formal_task is not None:
                        self._formal_task_scheduling.record_admission(
                            result.run_id, trusted_formal_task
                        )
                        self._load_formal_scheduling_locked(result.run_id)
                    elif event.event_type == EventType.INTERACTION_RESPONSE:
                        self._load_formal_scheduling_locked(result.run_id)
                    submission_stage = "submission.new.logical_thread_bind"
                    self._bind_or_inherit_logical_work_thread(
                        event,
                        result.run_id,
                        continuation_source_run_id=continuation_source_run_id,
                    )
                    if trusted_managed_child is not None and self._logical_work_threads is not None:
                        submission_stage = "submission.new.managed_child_bind"
                        self._logical_work_threads.register_managed_child_run(
                            owner_run_id=trusted_managed_child.parent_run_id,
                            child_run_id=result.run_id,
                        )
                elif continuation_source_run_id is not None:
                    submission_stage = "submission.new.continuation_target"
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_NOT_FOUND,
                        "A continuation target must be scheduled.",
                    )
                if on_accepted is not None:
                    submission_stage = "submission.new.on_accepted"
                    feedback_binding_pending=trusted_workbench_feedback is not None
                    on_accepted(result)
                    feedback_binding_pending=False
                if self._recorder is not None:
                    submission_stage = "submission.new.record_submission"
                    self._recorder.record_submission(event, result)
                if result.scheduled:
                    submission_stage = "submission.new.enqueue"
                    enqueue_registered_work()
            except Exception as exc:
                self._record_submission_failure(
                    exc, event=event, run_id=result.run_id, stage=submission_stage,
                )
                if result.scheduled and feedback_binding_pending:
                    # The original Run is durable. Its normal readiness gate
                    # holds the same work until an exact native rebind succeeds.
                    enqueue_registered_work()
                    self._condition.notify_all()
                elif result.scheduled:
                    try:
                        cancelled = self._repository.cancel_if_active(
                            result.run_id,
                            f"{HUB_XINGSHI_TRACE_WRITE_FAILED}: "
                            "submission was not fully scheduled",
                        )
                        self._record_run_state(cancelled.state)
                    except Exception as cancellation_error:
                        self._observe(
                            {
                                "event": "run.submission_rollback_failed",
                                "run_id": result.run_id,
                                "exception_type": type(
                                    cancellation_error
                                ).__name__,
                                "exception_message": str(cancellation_error),
                            }
                        )
                raise
            if result.scheduled:
                self._condition.notify_all()

        if (
            result.confirmation_authorization
            == ConfirmationAuthorization.DENIED
        ):
            self._publish_confirmation_denied(result.run_id, event)
        return result

    def _check_model_capacity_locked(self) -> None:
        if len(self._admitted_models) >= max(128, self._config.input_queue_size * 4):
            raise HubRuntimeError(HUB_INPUT_QUEUE_FULL, "Model admission capacity is full.", retryable=True)

    def admitted_model_snapshot(
        self, run_id: RunId, *, interaction_id: str | None = None,
    ) -> RunModelSnapshot | None:
        with self._condition:
            live = self._admitted_models.get(run_id)
        if live is not None or interaction_id is None or self._capture_model_snapshot is None:
            return live
        record = self._repository.get(run_id)
        pending = record.state.pending_interaction
        if pending is None or pending.interaction_id != interaction_id or not record.wait_model_binding:
            return None
        # Selector I/O must not hold either scheduler lock. Never resurrect a provider attempt.
        candidate = self._capture_model_snapshot()
        if candidate.interaction_binding(run_id, interaction_id) != record.wait_model_binding:
            return None
        with self._condition:
            if not self._accepting or self._repository.get(run_id).state.revision != record.state.revision:
                return None
            if run_id not in self._admitted_models:
                self._check_model_capacity_locked()
            return self._admitted_models.setdefault(run_id, replace(candidate, tool_continuation=None))

    def _record_submission_failure(
        self, error: Exception, *, event: InboundEvent, run_id: RunId, stage: str,
    ) -> None:
        try:
            evidence = collect_safe_exception_evidence(
                error, fallback_diagnostic_code="beichen.submission_failed",
            )
            error_code = evidence.diagnostic_code
            hub_code = error.code if isinstance(error, HubRuntimeError) else None
            if isinstance(hub_code, str) and getattr(
                hub_error_codes, hub_code.replace("-", "_"), None,
            ) == hub_code:
                error_code = hub_code
            payload: dict[str, Any] = {
                "event": "run.submission_failed",
                "run_id": run_id,
                "event_id": event.event_id,
                "stage": stage,
                "exception_type": evidence.exception_type,
                "error_code": error_code,
                "diagnostic_stack_fingerprint": evidence.diagnostic_stack_fingerprint,
            }
            if evidence.origin is not None:
                payload.update({
                    "origin_module": evidence.origin.module_basename,
                    "origin_function": evidence.origin.function,
                    "origin_line": evidence.origin.line,
                })
            self._observe(payload)
        except BaseException:
            # Supplementary diagnostics must never replace the submission error.
            pass

    def register_formal_task_dependency(
        self,
        parent_run_id: RunId,
        task: FormalTaskReference,
        *,
        generation: int,
    ) -> bool:
        """Bind a validated host receipt to its still-active tool caller."""
        with self._condition:
            if (
                generation != self.generation
                or not self._generation_active
                or parent_run_id not in self._active_runs
                or self._repository.get(parent_run_id).state.status
                != HubRunStatus.RUNNING
                or self._admitted_formal_tasks.get(parent_run_id) == task
            ):
                return False
            self._formal_task_scheduling.record_request(parent_run_id, task)
            self._requested_formal_tasks.setdefault(parent_run_id, set()).add(task)
            self._condition.notify_all()
            return True

    def _load_formal_scheduling_locked(self, run_id: RunId) -> None:
        state = self._formal_task_scheduling.load(run_id)
        if state.requested_tasks:
            self._requested_formal_tasks[run_id] = set(state.requested_tasks)
        if state.admitted_task is not None:
            metadata = self._repository.get(run_id).root_event.source.metadata
            if (
                metadata.get("formal_run_id") != state.admitted_task.formal_run_id
                or metadata.get("formal_job_id") != state.admitted_task.job_id
            ):
                raise ValueError("stored formal admission does not match its run")
            self._admitted_formal_tasks[run_id] = state.admitted_task

    def _track_formal_pending_locked(self, run_id: RunId) -> None:
        task = self._admitted_formal_tasks.get(run_id)
        if task is not None:
            self._pending_formal_tasks.setdefault(task, set()).add(run_id)

    def _untrack_formal_pending_locked(self, run_id: RunId) -> None:
        task = self._admitted_formal_tasks.get(run_id)
        pending = self._pending_formal_tasks.get(task) if task is not None else None
        if pending is not None:
            pending.discard(run_id)
            if not pending:
                self._pending_formal_tasks.pop(task, None)

    def _waits_for_formal_child_locked(self, run_id: RunId) -> bool:
        requested = self._requested_formal_tasks.get(run_id)
        if not requested:
            return False
        return any(
            any(child_run_id != run_id for child_run_id in self._pending_formal_tasks.get(task, ()))
            for task in requested
        )

    def _waits_for_managed_child_locked(self, run_id: RunId) -> bool:
        record = self._repository.get(run_id)
        return any(
            self._repository.get(child_id).state.status not in {
                HubRunStatus.COMPLETED, HubRunStatus.FAILED,
                HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT,
            }
            for child_id in record.managed_child_run_ids
        )

    def _queued_parent_has_later_message_locked(self, scheduling_key: str) -> bool:
        queue = self._queues.get(scheduling_key)
        return bool(queue and self._handoff_target_locked(queue[0], islice(queue, 1, None)))

    def _queued_parent_waits_for_formal_child_locked(self, scheduling_key: str) -> bool:
        queue = self._queues.get(scheduling_key)
        return bool(
            queue
            and self._waits_for_formal_child_locked(queue[0].run_id)
            and not self._queued_parent_has_later_message_locked(scheduling_key)
        )

    def _bind_or_inherit_logical_work_thread(
        self,
        event: InboundEvent,
        target_run_id: RunId,
        *,
        continuation_source_run_id: RunId | None,
    ) -> None:
        requires_thread = _requires_logical_work_thread(event)
        service = self._logical_work_threads
        if continuation_source_run_id is not None:
            if service is None or not requires_thread:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_NOT_FOUND,
                    "A continuation requires the logical work-thread service.",
                )
            # A repeated submit may arrive after the shared thread was already
            # released.  Its durable equal binding is sufficient idempotency
            # evidence; a different binding must still pass the normal fence.
            try:
                source_ref = service.thread_for_run(continuation_source_run_id).ref
                target_ref = service.thread_for_run(target_run_id).ref
            except HubRuntimeError:
                source_ref = None
                target_ref = None
            if source_ref is not None and source_ref == target_ref:
                return
            # The repository validates the source before it creates any target
            # thread, then atomically binds the new physical Run to that path.
            service.inherit_same_path(
                source_run_id=continuation_source_run_id,
                target_run_id=target_run_id,
            )
        elif service is not None and requires_thread:
            service.bind_run(target_run_id)

    def cancel(self, run_id: RunId, *, reason: str) -> RunRecord:
        """Persist cancellation and immediately evict queued in-memory work."""
        with self._condition:
            record = self._repository.cancel_if_active(run_id, reason)
            if record.state.status != HubRunStatus.CANCELLED:
                return record
            self._requested_formal_tasks.pop(run_id, None)
            self._admitted_models.pop(run_id, None)

            if run_id not in self._active_runs:
                self._untrack_formal_pending_locked(run_id)
                removed = 0
                for scheduling_key, items in tuple(self._queues.items()):
                    retained = deque(
                        work for work in items if work.run_id != run_id
                    )
                    removed += len(items) - len(retained)
                    if retained:
                        self._queues[scheduling_key] = retained
                    else:
                        self._queues.pop(scheduling_key, None)
                if removed:
                    self._capacity_used = max(0, self._capacity_used - removed)
                    self._session_order = deque(
                        scheduling_key
                        for scheduling_key in self._session_order
                        if scheduling_key in self._queues
                    )
            self._condition.notify_all()
        self._record_run_state(record.state)
        self._record_lifecycle_information(
            record,
            event_name="cancelled",
            data={"reason": reason},
        )
        for child_run_id in record.managed_child_run_ids:
            self.cancel(child_run_id, reason=f"managed_parent_cancelled:{run_id}:{reason}")
        return record

    def stop(self, *, graceful_timeout_seconds: float) -> bool:
        deadline = time.monotonic() + graceful_timeout_seconds
        with self._condition:
            self._accepting = False
            self._stopping = True
            self._condition.notify_all()
            while self._capacity_used > 0:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                self._condition.wait(timeout=remaining)
            timed_out = self._capacity_used > 0
            if timed_out:
                self._generation_active = False
                queued = [
                    work
                    for queue in self._queues.values()
                    for work in queue
                ]
                active_run_ids = list(self._active_runs)
                self._queues.clear()
                self._session_order.clear()
                self._active_sessions.clear()
                self._active_runs.clear()
                self._active_order.clear()
                self._requested_formal_tasks.clear()
                self._admitted_formal_tasks.clear()
                self._pending_formal_tasks.clear()
                self._capacity_used = 0
                self._condition.notify_all()
            else:
                queued = []
                active_run_ids = []
            self._admitted_models.clear()

        cancellation_reason = (
            f"{HUB_SHUTDOWN_CANCELLED}: "
            "runtime shutdown exceeded the graceful timeout"
        )
        for work in queued:
            record = self._repository.cancel_if_active(
                work.run_id,
                cancellation_reason,
            )
            self._record_run_state(record.state)
        for run_id in active_run_ids:
            record = self._repository.cancel_if_active(
                run_id,
                cancellation_reason,
            )
            self._record_run_state(record.state)

        scheduler = self._scheduler
        if scheduler is not None:
            scheduler.join(timeout=max(graceful_timeout_seconds, 0.1))

        executor = self._executor
        if executor is not None:
            executor.shutdown(wait=not timed_out, cancel_futures=timed_out)

        with self._condition:
            self._generation_active = False
            self._accepting = False
            self._effects_active = False
            self._condition.notify_all()
        return timed_out

    def _scheduler_loop(self) -> None:
        while True:
            dispatch: list[_WorkItem] = []
            with self._condition:
                while True:
                    if not self._generation_active:
                        return
                    if not self._effects_active:
                        self._condition.wait(
                            timeout=self._config.coordinator_interval_seconds
                        )
                        continue
                    if self._personality_switching:
                        self._condition.wait(
                            timeout=self._config.coordinator_interval_seconds
                        )
                        continue
                    available = (
                        self._effective_personality_concurrency()
                        - len(self._active_runs)
                    )
                    if available > 0:
                        while available > 0:
                            work = self._next_ready_work()
                            if work is None:
                                break
                            self._active_sessions.add(work.scheduling_key)
                            self._active_runs[work.run_id] = work.scheduling_key
                            self._active_order.append(work.run_id)
                            dispatch.append(work)
                            available -= 1
                    if dispatch:
                        break
                    if self._stopping and self._capacity_used == 0:
                        return
                    self._condition.wait(
                        timeout=self._config.coordinator_interval_seconds
                    )

            executor = self._executor
            if executor is None:
                return
            for work in dispatch:
                future = executor.submit(self._execute, work)
                future.add_done_callback(partial(self._work_finished, work))

    def _effective_personality_concurrency(self) -> int:
        if BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT == 1:
            return 1
        if self._personality_capacity_provider is None:
            return min(self._config.worker_threads, _MAX_PERSONALITY_WORKERS)
        try:
            probed = self._personality_capacity_provider()
        except Exception:
            return 1
        if not isinstance(probed, int) or isinstance(probed, bool) or probed < 1:
            return 1
        return min(_MAX_PERSONALITY_WORKERS, probed)

    def _advance_bootstrap(
        self,
        stage: str,
        *,
        detail: Mapping[str, str | int | bool | None] | None = None,
    ) -> None:
        if self._bootstrap_progress is not None:
            self._bootstrap_progress.advance(
                stage,
                component="run_coordinator",
                detail=detail,
            )

    def _next_ready_work(self) -> _WorkItem | None:
        if self._logical_work_threads is not None:
            continuation_paths = self._logical_work_threads.queued_handoff_paths()
            self._session_order = deque(
                sorted(self._session_order, key=lambda key: key not in continuation_paths)
            )
        count = len(self._session_order)
        for _ in range(count):
            scheduling_key = self._session_order.popleft()
            queue = self._queues.get(scheduling_key)
            if not queue:
                self._queues.pop(scheduling_key, None)
                continue
            if scheduling_key in self._active_sessions:
                self._session_order.append(scheduling_key)
                continue
            if self._queued_parent_waits_for_formal_child_locked(scheduling_key):
                self._session_order.append(scheduling_key)
                continue
            if self._waits_for_managed_child_locked(queue[0].run_id):
                self._session_order.append(scheduling_key)
                continue
            if queue[0].not_before_monotonic > time.monotonic():
                self._session_order.append(scheduling_key)
                continue
            if not self._work_execution_ready(queue[0]):
                self._session_order.append(scheduling_key)
                continue
            work = queue.popleft()
            if queue:
                self._session_order.append(scheduling_key)
            else:
                self._queues.pop(scheduling_key, None)
            return work
        return None

    def _work_execution_ready(self, work: _WorkItem) -> bool:
        if self._execution_ready is None:
            return True
        try:
            # The callback may only inspect local authority state, never perform I/O.
            return self._execution_ready(work.root_event, work.run_id) is True
        except Exception:
            return False

    def _execute(self, work: _WorkItem) -> None:
        if not self._is_work_active(work):
            return
        try:
            admitted = self._repository.get(work.run_id)
            if admitted.managed_child_binding is not None:
                parent = self._repository.get(admitted.managed_child_binding.parent_run_id)
                if parent.state.status in {
                    HubRunStatus.COMPLETED, HubRunStatus.FAILED,
                    HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT,
                }:
                    self.cancel(work.run_id, reason=f"managed_parent_terminal:{parent.state.run_id}")
                    return
            record = self._repository.claim_for_execution(
                work.run_id,
                generation=work.generation,
                lease_id=work.lease_id,
            )
            self._record_run_state(record.state)
            logical_work_thread = None
            if (
                self._logical_work_threads is not None
                and _requires_logical_work_thread(record.trigger_event)
            ):
                gate = self._logical_work_threads.prepare_for_model(
                    record.state.run_id,
                )
                if not gate.ready:
                    if gate.retry_after_seconds is None:
                        self._fail_run(
                            work,
                            code=HUB_WORK_THREAD_LEDGER_NOT_READY,
                            public_message=(
                                "The work ledger is closing or unavailable for this run."
                            ),
                            internal_message=gate.reason,
                        )
                    else:
                        self._defer_for_ledger(
                            work,
                            retry_after_seconds=gate.retry_after_seconds,
                            reason=gate.reason or "m02_ledger_receipt_pending",
                        )
                    return
                logical_work_thread = gate.ref
            prepared_information = None
            resumed_root_information = None
            if record.trigger_event.event_type == EventType.SYSTEM_EVENT:
                if self._recorder is not None:
                    self._recorder.record_input_processed(
                        record.trigger_event,
                        record.state.run_id,
                        timestamp=record.state.started_at,
                    )
            elif self._information_control is not None:
                prepared_information = self._information_control.prepare_inbound(
                    record.trigger_event,
                    record.state.run_id,
                )
                if (record.trigger_event.event_id != record.root_event.event_id
                        and record.root_event.event_type != EventType.SYSTEM_EVENT):
                    resumed_root_information = self._information_control.project_journaled_root(
                        record.root_event.event_id, record.state.run_id,
                    )
                if record.managed_child_binding is not None and record.managed_child_binding.principal_id is not None:
                    actual_identity = prepared_information.model_visible_information.identity
                    if actual_identity.canonical_subject_id != record.managed_child_binding.principal_id:
                        raise ValueError("managed child original channel no longer resolves to the admitted caller")
            elif self._recorder is not None:
                self._recorder.record_input_processed(
                    record.trigger_event,
                    record.state.run_id,
                    timestamp=record.state.started_at,
                )
            if (record.trigger_event.event_type == EventType.INTERACTION_RESPONSE
                    and work.model_snapshot is not None and work.model_snapshot.primary is None):
                # The answer is journaled, but no pending approved effect may execute on an unproved route.
                self._fail_run(
                    work, code=HUB_INTERACTION_MODEL_UNAVAILABLE,
                    public_message=_public_error_message(HUB_INTERACTION_MODEL_UNAVAILABLE, ""),
                    internal_message="The original model binding for the interaction could not be recovered.",
                )
                return
            context = RunContext(
                run_state=record.state,
                root_event=record.root_event,
                trigger_event=record.trigger_event,
                generation=work.generation,
                model_snapshot=work.model_snapshot,
                resumed_root_information=resumed_root_information,
                model_visible_information=(
                    prepared_information.model_visible_information
                    if prepared_information is not None
                    else None
                ),
                logical_work_thread=logical_work_thread,
                budget_owner_run_id=(
                    record.managed_child_binding.budget_owner_run_id
                    if record.managed_child_binding is not None
                    else (record.state.run_id if record.managed_child_run_ids else None)
                ),
                managed_child_binding=record.managed_child_binding,
                governance_caller_binding=(
                    GovernanceCallerBinding(
                        run_id=record.state.run_id,
                        principal_id=record.managed_child_binding.principal_id,
                        permission_group_id=record.managed_child_binding.permission_group_id,
                        governance_revision=record.managed_child_binding.governance_revision,
                    )
                    if record.managed_child_binding is not None
                    and record.managed_child_binding.principal_id is not None
                    else None
                ),
                managed_child_terminals=tuple(
                    receipt for child_id in record.managed_child_run_ids
                    if (receipt := terminal_receipt_for_record(self._repository.get(child_id))) is not None
                ),
                _record_managed_child_evidence=(
                    (lambda evidence: self._repository.record_managed_child_evidence(
                        work.run_id, evidence, generation=work.generation, lease_id=work.lease_id,
                    ))
                    if record.managed_child_binding is not None
                    else None
                ),
                _advance_phase=lambda phase, invocation_id: self._advance_phase(
                    work,
                    phase,
                    invocation_id,
                ),
                _publish=lambda kind, items, metadata, emission_key: self._publish_for_work(
                    work,
                    kind,
                    items,
                    metadata,
                    emission_key,
                ),
                _is_cancelled=lambda: self._is_work_cancelled(work),
                _has_later_input=lambda: self._has_later_input(work),
                _next_later_input=lambda: self._next_later_input(work),
                _is_auxiliary_attention=lambda: self._is_auxiliary_attention(work),
                _safe_boundary_reason=lambda: self._safe_boundary_reason(work),
                _begin_effect=lambda: self._begin_effect(work),
                _inherit_later_input_work_thread=(
                    lambda target_run_id: self._inherit_later_input_work_thread(
                        work,
                        target_run_id,
                    )
                ),
            )
            with capture_run_model_scope(context):
                directive = self._processor.process(context)
            context.raise_if_cancelled()
            self._apply_directive(work, directive)
        except RunCancelledError:
            return
        except Exception as exc:
            # A processor can finish unwinding after an external cancellation.
            # The cancelled terminal state owns that outcome; do not overwrite it
            # with a synthetic processor failure or emit misleading diagnostics.
            if self._is_work_cancelled(work):
                return
            if self._recorder is not None:
                try:
                    evidence = collect_safe_exception_evidence(exc)
                    origin = (
                        {
                            "module_basename": evidence.origin.module_basename,
                            "function": evidence.origin.function,
                            "line": evidence.origin.line,
                        }
                        if evidence.origin is not None
                        else None
                    )
                    self._recorder.record_error(
                        name="run.processor_failed",
                        source_component="beichen.coordinator",
                        run_id=work.run_id,
                        payload={
                            "generation": work.generation,
                            "exception_type": type(exc).__name__,
                            "exception_message": str(exc),
                            "diagnostic_code": evidence.diagnostic_code,
                            "failure_component": evidence.component_name,
                            "failure_stage": evidence.stage_id,
                            "diagnostic_stack_fingerprint": (
                                evidence.diagnostic_stack_fingerprint
                            ),
                            "origin": origin,
                            "diagnostic_evidence_incomplete": evidence.incomplete,
                        },
                    )
                except Exception as recorder_exc:
                    # Diagnostics are supplementary. A broken recorder must not
                    # leave the poison run RUNNING and block its scheduling lane.
                    self._observe(
                        {
                            "event": "run.processor_failure_record_failed",
                            "run_id": work.run_id,
                            "generation": work.generation,
                            "exception_type": type(recorder_exc).__name__,
                            "exception_message": str(recorder_exc),
                        }
                    )
            self._observe(
                {
                    "event": "run.processor_failed",
                    "run_id": work.run_id,
                    "generation": work.generation,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
            if not self._is_work_cancelled(work):
                try:
                    self._fail_run(
                        work,
                        code=HUB_PROCESSOR_FAILED,
                        public_message="The run could not be completed.",
                        internal_message=f"{type(exc).__name__}: {exc}",
                    )
                except RunCancelledError:
                    return
                except Exception:
                    if self._is_work_cancelled(work):
                        return
                    raise

    def _apply_directive(
        self,
        work: _WorkItem,
        directive: RunDirective,
    ) -> None:
        if directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY:
            record = self._transition_current(work, HubRunStatus.QUEUED)
            self._record_lifecycle_information(
                record,
                event_name="safe_boundary_checkpoint",
                data={"reason": directive.safe_boundary_reason},
            )
            with self._condition:
                queued_work = _WorkItem(
                    run_id=work.run_id,
                    scheduling_key=record.scheduling_key,
                    generation=self.generation,
                    lease_id=uuid4().hex,
                    root_event=record.root_event,
                    model_snapshot=work.model_snapshot,
                )
                queue = self._queues.setdefault(record.scheduling_key, deque())
                was_empty = not queue
                queue.appendleft(queued_work)
                if was_empty:
                    self._session_order.appendleft(record.scheduling_key)
                if directive.safe_boundary_reason == "direct_user_interaction":
                    self._prioritize_direct_sessions_locked()
                self._capacity_used += 1
                self._condition.notify_all()
            self._observe(
                {
                    "event": "run.safe_boundary_requeued",
                    "run_id": work.run_id,
                    "reason": directive.safe_boundary_reason,
                }
            )
            return
        if directive.kind == RunDirectiveKind.COMPLETE:
            record = self._transition_current(
                work,
                HubRunStatus.COMPLETED,
                completion_reason=directive.safe_boundary_reason,
            )
            if directive.safe_boundary_reason is not None:
                self._record_lifecycle_information(
                    record,
                    event_name="safe_boundary_handoff",
                    data={"reason": directive.safe_boundary_reason},
                )
            return
        if directive.kind == RunDirectiveKind.FAIL:
            self._fail_run(
                work,
                code=directive.failure_code or HUB_PROCESSOR_FAILED,
                public_message=(
                    directive.public_message
                    or "The run could not be completed."
                ),
                internal_message=directive.internal_message,
                model_failure_diagnostic=directive.model_failure_diagnostic,
            )
            return
        if directive.kind == RunDirectiveKind.TIME_OUT:
            self._time_out_run(
                work,
                code=directive.failure_code or HUB_PROCESSOR_FAILED,
                public_message=(
                    directive.public_message
                    or "The run exceeded its execution limit."
                ),
                internal_message=directive.internal_message,
            )
            return

        pending = directive.pending_interaction
        if pending is None:
            raise ValueError("wait directive is missing pending interaction")
        target = {
            RunDirectiveKind.WAIT_FOR_INPUT: HubRunStatus.WAITING_FOR_INPUT,
            RunDirectiveKind.WAIT_FOR_CONFIRMATION: (
                HubRunStatus.WAITING_FOR_CONFIRMATION
            ),
        }[directive.kind]
        waiting_record = self._transition_current(
            work,
            target,
            pending_interaction=pending,
        )
        self._record_lifecycle_information(
            waiting_record,
            event_name="waiting",
            data={
                "interaction_id": pending.interaction_id,
                "interaction_kind": pending.kind.value,
                "expires_at": (
                    pending.expires_at.isoformat()
                    if pending.expires_at is not None
                    else None
                ),
            },
        )
        try:
            if target == HubRunStatus.WAITING_FOR_INPUT:
                items: list[HubResponseItem] = [
                    ResponseInputRequestItem(
                        interaction_id=pending.interaction_id,
                        prompt=pending.prompt,
                        expected_format=pending.expected_format,
                        options=pending.options,
                        expires_at=pending.expires_at,
                        metadata=pending.metadata,
                    )
                ]
            else:
                items = [
                    ResponseConfirmationRequestItem(
                        interaction_id=pending.interaction_id,
                        prompt=pending.prompt,
                        subject=pending.subject or "confirmation",
                        expires_at=pending.expires_at,
                        metadata=pending.metadata,
                    )
                ]
            self._publish_for_work(
                work,
                HubResponseKind.INTERACTION,
                items,
                None,
                f"interaction:{pending.interaction_id}",
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.interaction_publish_failed",
                    "run_id": work.run_id,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
            self._fail_run(
                work,
                code=HUB_PROCESSOR_FAILED,
                public_message="The interaction request could not be delivered.",
                internal_message=f"{type(exc).__name__}: {exc}",
            )

    def _defer_for_ledger(
        self,
        work: _WorkItem,
        *,
        retry_after_seconds: float,
        reason: str,
    ) -> None:
        """Return a claimed Run to the normal queue without allowing a model call."""

        record = self._transition_current(work, HubRunStatus.QUEUED)
        with self._condition:
            queued_work = _WorkItem(
                run_id=work.run_id,
                scheduling_key=record.scheduling_key,
                generation=self.generation,
                lease_id=uuid4().hex,
                root_event=record.root_event,
                not_before_monotonic=time.monotonic() + retry_after_seconds,
                model_snapshot=work.model_snapshot,
            )
            queue = self._queues.setdefault(record.scheduling_key, deque())
            was_empty = not queue
            queue.appendleft(queued_work)
            if was_empty:
                self._session_order.appendleft(record.scheduling_key)
            self._capacity_used += 1
            self._condition.notify_all()
        self._observe(
            {
                "event": "run.ledger_ready_deferred",
                "run_id": work.run_id,
                "reason": reason,
            }
        )

    def _advance_phase(
        self,
        work: _WorkItem,
        phase: HubRunPhase,
        current_invocation_id: InvocationId | None,
    ) -> Any:
        if self._is_work_cancelled(work):
            raise RunCancelledError("run generation is no longer active")
        try:
            record = self._repository.advance_phase(
                work.run_id,
                phase,
                current_invocation_id=current_invocation_id,
                generation=work.generation,
                lease_id=work.lease_id,
            )
            self._record_run_state(record.state)
            return record.state
        except Exception as exc:
            if self._is_work_cancelled(work):
                raise RunCancelledError(
                    "run generation is no longer active"
                ) from exc
            raise

    def _publish_for_work(
        self,
        work: _WorkItem,
        kind: HubResponseKind,
        items: list[HubResponseItem],
        metadata: Mapping[str, Any] | None,
        emission_key: str | None = None,
    ) -> HubResponse | None:
        with self._condition:
            if not self._is_work_active(work):
                raise RunCancelledError("run generation is no longer active")
            reason = self._safe_boundary_reason_locked(work)
            if reason is not None:
                raise RunSafeBoundaryRequested(reason)
            record = self._repository.get(work.run_id)
            return self._publish_response(
                work.run_id,
                record.trigger_event,
                kind,
                items,
                metadata,
                emission_key,
            )

    def _transition_current(
        self,
        work: _WorkItem,
        target: HubRunStatus,
        *,
        terminal_response_intent: TerminalResponseIntent | None = None,
        **kwargs: Any,
    ) -> RunRecord:
        if not self._is_work_active(work):
            raise RunCancelledError("run generation is no longer active")
        record = self._repository.get(work.run_id)
        if record.state.status in {
            HubRunStatus.COMPLETED,
            HubRunStatus.FAILED,
            HubRunStatus.CANCELLED,
            HubRunStatus.TIMED_OUT,
        }:
            raise RunCancelledError("run already reached a terminal state")
        state = record.state.transition(target, **kwargs)
        if terminal_response_intent is not None and isinstance(
            self._repository,
            TerminalResponseIntentWriterExtension,
        ):
            record = self._repository.replace_state_with_terminal_intent(
                work.run_id,
                expected_revision=record.state.revision,
                state=state,
                terminal_response_intent=terminal_response_intent,
                generation=work.generation,
                lease_id=work.lease_id,
            )
        else:
            wait_binding = None
            # Desktop startup deliberately closes its own unfinished interaction cards.
            if (state.pending_interaction is not None and work.model_snapshot is not None
                    and not is_native_default_run(record)):
                wait_binding = work.model_snapshot.interaction_binding(
                    work.run_id, state.pending_interaction.interaction_id,
                )
            record = self._repository.replace_state(
                work.run_id,
                expected_revision=record.state.revision,
                state=state,
                generation=work.generation,
                lease_id=work.lease_id,
                **({"wait_model_binding": wait_binding} if wait_binding else {}),
            )
        self._record_run_state(record.state)
        return record

    def _fail_run(
        self,
        work: _WorkItem,
        *,
        code: str,
        public_message: str,
        internal_message: str | None,
        model_failure_diagnostic: ModelFailureDiagnostic | None = None,
    ) -> None:
        if self._is_work_cancelled(work):
            return
        items: list[HubResponseItem] = [
            ResponseErrorItem(
                code=code,
                message=_public_error_message(
                    code,
                    public_message,
                ),
            )
        ]
        intent = TerminalResponseIntent(
            kind=HubResponseKind.ERROR,
            items=items,
            metadata=(
                {
                    "model_failure_diagnostic": model_failure_diagnostic.model_dump(
                        mode="json"
                    )
                }
                if model_failure_diagnostic is not None
                else {}
            ),
            emission_key=f"error:{work.run_id}:{code}",
        )
        try:
            failed_record = self._transition_current(
                work,
                HubRunStatus.FAILED,
                terminal_response_intent=intent,
                failure_code=code,
                failure_message=internal_message or public_message,
            )
            self._record_lifecycle_information(
                failed_record,
                event_name="failed",
                data={
                    "failure_code": code,
                    "effect_status": (
                        "unknown"
                        if code == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
                        else "closed"
                    ),
                },
            )
        except RunCancelledError:
            return
        except Exception:
            if self._is_work_cancelled(work):
                return
            raise
        try:
            self._publish_for_work(
                work,
                intent.kind,
                intent.items,
                intent.metadata,
                intent.emission_key,
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.error_publish_failed",
                    "run_id": work.run_id,
                    "error_code": code,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
        self._submit_error_diagnostic(
            work,
            code=code,
            public_message=public_message,
            internal_message=internal_message,
        )

    def _time_out_run(
        self,
        work: _WorkItem,
        *,
        code: str,
        public_message: str,
        internal_message: str | None,
    ) -> None:
        if not self._is_work_active(work):
            return
        items: list[HubResponseItem] = [
            ResponseErrorItem(
                code=code,
                message=_public_error_message(
                    code,
                    public_message,
                ),
                retryable=True,
            )
        ]
        intent = TerminalResponseIntent(
            kind=HubResponseKind.ERROR,
            items=items,
            emission_key=f"timeout:{work.run_id}:{code}",
        )
        timed_out_record = self._transition_current(
            work,
            HubRunStatus.TIMED_OUT,
            terminal_response_intent=intent,
        )
        self._record_lifecycle_information(
            timed_out_record,
            event_name="timed_out",
            data={
                "failure_code": code,
                "effect_status": (
                    "unknown"
                    if code
                    in {
                        HUB_LLM_INVOCATION_TIMEOUT,
                        HUB_CAPABILITY_EXECUTION_TIMEOUT,
                    }
                    else "closed"
                ),
            },
        )
        if self._recorder is not None:
            self._recorder.record_error(
                name="run.timed_out",
                source_component="beichen.coordinator",
                run_id=work.run_id,
                payload={
                    "error_code": code,
                    "internal_message": internal_message,
                },
            )
        try:
            self._publish_for_work(
                work,
                intent.kind,
                intent.items,
                intent.metadata,
                intent.emission_key,
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.timeout_publish_failed",
                    "run_id": work.run_id,
                    "error_code": code,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
        self._submit_error_diagnostic(
            work,
            code=code,
            public_message=public_message,
            internal_message=internal_message,
        )

    def _submit_error_diagnostic(
        self,
        work: _WorkItem,
        *,
        code: str,
        public_message: str,
        internal_message: str | None,
    ) -> None:
        try:
            record = self._repository.get(work.run_id)
            payload = {
                "failure_code": code,
                "public_message": public_message,
                "internal_message": internal_message,
                "run_status": record.state.status.value,
                "run_revision": record.state.revision,
                "root_event_id": record.root_event.event_id,
                "trigger_event_id": record.trigger_event.event_id,
                "requires_same_lifecycle_review": True,
            }
            if self._recorder is not None:
                self._recorder.record_error(
                    name="run.diagnostic_required",
                    source_component="beichen.coordinator",
                    run_id=work.run_id,
                    event_id=record.trigger_event.event_id,
                    payload=payload,
                )
            self._observe(
                {
                    "event": "run.diagnostic_required",
                    "run_id": work.run_id,
                    "error_code": code,
                    "run_revision": record.state.revision,
                }
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.error_diagnostic_record_failed",
                    "run_id": work.run_id,
                    "error_code": code,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )

    def _publish_confirmation_denied(
        self,
        run_id: RunId,
        event: InboundEvent,
    ) -> None:
        try:
            self._publish_response(
                run_id,
                event,
                HubResponseKind.ERROR,
                [
                    ResponseErrorItem(
                        code=HUB_CONFIRMATION_ACTOR_DENIED,
                        message="This confirmation requires authorization.",
                    )
                ],
                None,
                f"confirmation-denied:{event.event_id}",
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "confirmation.denial_publish_failed",
                    "run_id": run_id,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )

    def _is_work_active(self, work: _WorkItem) -> bool:
        with self._condition:
            return (
                self._generation_active
                and work.generation == self.generation
                and work.run_id in self._active_runs
            )

    def _is_work_cancelled(self, work: _WorkItem) -> bool:
        if not self._is_work_active(work):
            return True
        try:
            return self._repository.get(work.run_id).state.status in {
                HubRunStatus.COMPLETED,
                HubRunStatus.FAILED,
                HubRunStatus.CANCELLED,
                HubRunStatus.TIMED_OUT,
            }
        except Exception:
            return True

    def _work_finished(
        self,
        work: _WorkItem,
        future: Future[None],
    ) -> None:
        try:
            future.result()
        except RunCancelledError:
            pass
        except Exception as exc:
            if not self._is_work_cancelled(work):
                self._observe(
                    {
                        "event": "run.worker_failed",
                        "run_id": work.run_id,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )
        with self._condition:
            scheduling_key = self._active_runs.pop(work.run_id, None)
            try:
                self._active_order.remove(work.run_id)
            except ValueError:
                pass
            if scheduling_key is not None:
                self._active_sessions.discard(scheduling_key)
                self._capacity_used -= 1
            if (
                work.run_id in self._requested_formal_tasks
                or work.run_id in self._admitted_formal_tasks
            ):
                record = self._repository.get(work.run_id)
                if record.state.status != HubRunStatus.QUEUED:
                    self._untrack_formal_pending_locked(work.run_id)
                if record.state.status in {
                    HubRunStatus.COMPLETED,
                    HubRunStatus.FAILED,
                    HubRunStatus.CANCELLED,
                    HubRunStatus.TIMED_OUT,
                }:
                    self._requested_formal_tasks.pop(work.run_id, None)
                    self._admitted_formal_tasks.pop(work.run_id, None)
            self._condition.notify_all()

    def _observe(self, payload: dict[str, Any]) -> None:
        if self._observer is None:
            return
        try:
            self._observer({"component": "beichen.coordinator", **payload})
        except Exception:
            return

    def _record_run_state(self, state: Any) -> None:
        self._observe({"event": "run.activity_changed"})
        # A Run can leave RUNNING for a resumable waiting/checkpoint state while
        # another Run is still using the same logical work thread.  Parking from
        # that intermediate state races the other Run's model gate and can make
        # the shared ledger look idle too early.  Only a terminal Run may ask the
        # repository to park, and the terminal-aware operation itself verifies
        # that every bound Run is terminal before changing the thread state.
        terminal_statuses = {
            HubRunStatus.COMPLETED,
            HubRunStatus.FAILED,
            HubRunStatus.CANCELLED,
            HubRunStatus.TIMED_OUT,
        }
        if state.status in terminal_statuses:
            with self._condition:
                self._admitted_models.pop(state.run_id, None)
        if (
            self._logical_work_threads is not None
            and state.status in terminal_statuses
        ):
            try:
                self._logical_work_threads.park_after_terminal_run(state.run_id)
            except Exception as exc:
                self._observe(
                    {
                        "event": "logical_work_thread.park_failed",
                        "run_id": state.run_id,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )
        if (
            state.status
            in {
                HubRunStatus.COMPLETED,
                HubRunStatus.FAILED,
                HubRunStatus.CANCELLED,
                HubRunStatus.TIMED_OUT,
            }
            and self._terminal_run_observer is not None
        ):
            try:
                self._terminal_run_observer(str(state.run_id))
            except Exception:
                pass
        if self._recorder is not None:
            self._recorder.record_run_state(
                state,
                generation=self.generation,
            )

    def _record_lifecycle_information(
        self,
        record: RunRecord,
        *,
        event_name: str,
        data: Mapping[str, object],
    ) -> None:
        if self._information_control is None:
            return
        try:
            self._information_control.record_lifecycle_information(
                event=record.trigger_event,
                run_id=str(record.state.run_id),
                event_name=event_name,
                observed_at=record.state.updated_at,
                data={"run_revision": record.state.revision, **dict(data)},
                idempotency_key=(
                    f"lifecycle:{record.state.run_id}:"
                    f"{event_name}:{record.state.revision}"
                ),
                step_id=(
                    str(record.state.current_invocation_id)
                    if record.state.current_invocation_id is not None
                    else None
                ),
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.lifecycle_information_deferred",
                    "run_id": record.state.run_id,
                    "lifecycle_event": event_name,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )

    def _has_later_input(self, work: _WorkItem) -> bool:
        return self._next_later_input(work) is not None

    def _safe_boundary_reason(self, work: _WorkItem) -> str | None:
        with self._condition:
            if not self._is_work_active(work):
                return None
            return self._safe_boundary_reason_locked(work)

    def _safe_boundary_reason_locked(self, work: _WorkItem) -> str | None:
        if self._personality_switching:
            return "personality_model_switch"
        if self._waits_for_managed_child_locked(work.run_id):
            return "managed_child_dependency"
        # Only a message can receive a handoff; system events keep their FIFO turn.
        if self._next_later_input(work) is not None:
            return "later_same_path_input"
        if self._waits_for_formal_child_locked(work.run_id):
            return "formal_task_dependency"
        try:
            current = self._repository.get(work.run_id)
        except Exception:
            return None
        if (
            not current.trigger_event.direct_user_interaction
            and not (
                current.trigger_event.event_type == EventType.MESSAGE
                and current.trigger_event.reply_target is not None
                and str(current.trigger_event.source.metadata.get("reply_policy", ""))
                not in {"no_reply", "silent_task"}
            )
            and self._pending_direct_interaction_locked(other_than=work.scheduling_key)
        ):
            return "direct_user_interaction"
        return None

    def _pending_direct_interaction_locked(self, *, other_than: str) -> bool:
        return any(
            self._queued_head_is_direct_locked(scheduling_key)
            for scheduling_key in self._session_order
            if scheduling_key != other_than
        )

    def _queued_head_is_direct_locked(self, scheduling_key: str) -> bool:
        queue = self._queues.get(scheduling_key)
        if not queue:
            return False
        if self._queued_parent_waits_for_formal_child_locked(scheduling_key):
            return False
        if self._waits_for_managed_child_locked(queue[0].run_id):
            return False
        try:
            record = self._repository.get(queue[0].run_id)
        except Exception:
            return False
        return (
            record.trigger_event.direct_user_interaction
            and not (
                record.trigger_event.event_type == EventType.MESSAGE
                and not record.trigger_event.metadata.get("beichen_agent_task_feedback")
                and str(record.trigger_event.source.metadata.get("reply_policy", ""))
                in {"no_reply", "silent_task"}
            )
        )

    def _prioritize_direct_sessions_locked(self) -> None:
        direct: list[str] = []
        background: list[str] = []
        for scheduling_key in self._session_order:
            target = (
                direct
                if self._queued_head_is_direct_locked(scheduling_key)
                else background
            )
            target.append(scheduling_key)
        self._session_order = deque((*direct, *background))

    def _begin_effect(self, work: _WorkItem) -> str | None:
        with self._condition:
            if not self._is_work_active(work):
                raise RunCancelledError("run generation is no longer active")
            return self._safe_boundary_reason_locked(work)

    def _next_later_input(self, work: _WorkItem) -> tuple[str, str] | None:
        with self._condition:
            return self._handoff_target_locked(work, self._queues.get(work.scheduling_key, ()))

    def _handoff_target_locked(
        self, source: _WorkItem, candidates: Iterable[_WorkItem],
    ) -> tuple[str, str] | None:
        # Private task feedback is a distinct model turn on its owner's path,
        # not a successor to a user reply or a prompt to pass to the next user.
        if _private_task_feedback(source.root_event):
            return None
        for candidate in candidates:
            record = self._repository.get(candidate.run_id)
            event = record.trigger_event
            if _private_task_feedback(event):
                return None
            if event.event_type != EventType.MESSAGE and not is_speech_delivery_feedback(event):
                return None
            if (
                not event.metadata.get("beichen_agent_task_feedback")
                and str(event.source.metadata.get("reply_policy", ""))
                in {"no_reply", "silent_task"}
            ):
                if event.execution is not None:
                    return None
                continue
            root = source.root_event
            if (
                root.event_type == event.event_type == EventType.MESSAGE
                and root.actor.kind == event.actor.kind == ActorKind.USER
                and (
                    root.actor.external_id != event.actor.external_id
                    or native_dialogue_scope(root) != native_dialogue_scope(event)
                )
            ):
                # Sharing a channel is not permission to inherit another speaker's active tool state.
                return None
            return str(record.state.run_id), str(record.root_event.event_id)
        return None

    def _inherit_later_input_work_thread(
        self,
        work: _WorkItem,
        target_run_id: RunId,
    ) -> Any:
        service = self._logical_work_threads
        if not self._is_work_active(work):
            raise RunCancelledError("run generation is no longer active")
        target = self._repository.get(target_run_id)
        if target.scheduling_key != work.scheduling_key:
            raise ValueError("formal dependency handoff requires the same channel path")
        inherited = (
            service.inherit_same_path(
                source_run_id=work.run_id,
                target_run_id=target_run_id,
            )
            if service is not None
            else None
        )
        with self._condition:
            for task in self._requested_formal_tasks.get(work.run_id, ()):
                self._formal_task_scheduling.record_request(target_run_id, task)
                self._requested_formal_tasks.setdefault(target_run_id, set()).add(task)
        return inherited

    def _is_auxiliary_attention(self, work: _WorkItem) -> bool:
        with self._condition:
            return bool(
                self._active_order
                and self._active_order[0] != work.run_id
            )
