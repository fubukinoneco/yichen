from __future__ import annotations

from .speech_delivery import is_speech_delivery_feedback

import queue
import threading
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any

from .bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from .confirmation_policy import (
    ConfirmationPolicy,
    SameActorConfirmationPolicy,
)
from .contracts import (
    HubHealthSnapshot,
    HubLifecycleStatus,
    HubResponse,
    HubResponseItem,
    HubResponseKind,
    HubRunState,
    HubRunStatus,
    InboundEvent,
    EventType,
    InteractionResponsePayload,
    ResponseConfirmationRequestItem,
    ResponseErrorItem,
    ResponseDeliveryResult,
    ResponseInputRequestItem,
    RunId,
    SubmissionResult,
    canonical_json_hash,
    response_id_for_emission,
    utc_now,
)
from .coordinator import ProcessObserver, RunCoordinator
from .contracts.managed_child import ManagedChildBinding
from .formal_task_scheduling import (
    FormalTaskReference,
    FormalTaskSchedulingRepository,
    InMemoryFormalTaskSchedulingRepository,
)
from .delivery import (
    InMemoryResponseOutboxRepository,
    ResponseDeliveryService,
)
from .errors import (
    HUB_INTERACTION_EXPIRED,
    HUB_RUNTIME_DEGRADED_INGRESS_DENIED,
    HUB_RUNTIME_NOT_RUNNING,
    HUB_RUNTIME_START_FAILED,
    HUB_RUNTIME_STOP_FAILED,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from .processor import (
    RunModelSnapshot,
    ManagedRuntimeComponent,
    RunProcessor,
    RuntimeEventSource,
)
from .run_repository import (
    AdmissionAckClassification,
    AdmissionAckConfirmation,
    AdmissionAckPage,
    AdmissionAckResolver,
    AdmissionAcknowledgementRepositoryExtension,
    AdmissionInventoryRepositoryExtension,
    AdmissionAckRunInventory,
    InMemoryRunRepository,
    NATIVE_RESPONSE_CLOSURE_REASONS,
    NativeResponseClosureExtension,
    RunRepository,
    TerminalResponseIntent,
    TerminalResponseIntentReaderExtension,
    TerminalResponseIntentWriterExtension,
    WaitingRunRepositoryExtension,
    is_native_default_run,
    native_response_delivery_closed,
)
from .runtime_config import HubConfigStore, HubRuntimeConfig

if TYPE_CHECKING:
    from .information_control import InformationControlService, LegacyInboundEventAdapter
    from .logical_work_thread import LogicalWorkThreadService
    from .xingshi_graph.recorder import XingshiRecorder


class BeichenHubRuntime:
    def __init__(
        self,
        *,
        processor: RunProcessor,
        config: HubRuntimeConfig | None = None,
        config_dir: str | Path | None = None,
        repository: RunRepository | None = None,
        confirmation_policy: ConfirmationPolicy | None = None,
        components: tuple[ManagedRuntimeComponent, ...] = (),
        event_sources: tuple[RuntimeEventSource, ...] = (),
        optional_component_names: frozenset[str] = frozenset(),
        optional_event_source_names: frozenset[str] = frozenset(),
        logical_work_threads_available: Callable[[], bool] | None = None,
        event_source_names_requiring_logical_work_threads: frozenset[str] = (
            frozenset()
        ),
        degraded_ingress_predicate: Callable[[InboundEvent], bool] | None = None,
        process_observer: ProcessObserver | None = None,
        live_body_observer: Callable[[dict], None] | None = None,
        recorder: XingshiRecorder | None = None,
        response_delivery: ResponseDeliveryService | None = None,
        terminal_run_observer: Callable[[str], None] | None = None,
        personality_capacity_provider: Callable[[], int | None] | None = None,
        information_control: InformationControlService | None = None,
        logical_work_threads: LogicalWorkThreadService | None = None,
        information_adapter: LegacyInboundEventAdapter | None = None,
        native_response_delivery_closer: Callable[
            [str, str], tuple[ResponseDeliveryResult, ...]
        ] | None = None,
        formal_task_scheduling: FormalTaskSchedulingRepository | None = None,
        capture_model_snapshot: Callable[[], RunModelSnapshot] | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self.config = config or HubConfigStore(config_dir).load_runtime()
        self._processor = processor
        self._repository = repository or InMemoryRunRepository()
        self._confirmation_policy = confirmation_policy or SameActorConfirmationPolicy()
        self._components = components
        self._event_sources = event_sources
        component_names = {component.component_name for component in components}
        event_source_names = {source.component_name for source in event_sources}
        unknown_optional_components = optional_component_names - component_names
        unknown_optional_sources = optional_event_source_names - event_source_names
        unknown_threaded_sources = (
            event_source_names_requiring_logical_work_threads - event_source_names
        )
        if (
            unknown_optional_components
            or unknown_optional_sources
            or unknown_threaded_sources
        ):
            raise ValueError("optional runtime owner is not registered")
        self._optional_component_names = optional_component_names
        self._optional_event_source_names = optional_event_source_names
        self._logical_work_threads_available = logical_work_threads_available
        self._event_source_names_requiring_logical_work_threads = (
            event_source_names_requiring_logical_work_threads
        )
        self._degraded_ingress_predicate = degraded_ingress_predicate
        self._observer = process_observer
        from .live_conversation import LiveConversationProjection
        self.live_conversation = LiveConversationProjection(live_body_observer)
        self._recorder = recorder
        self._terminal_run_observer = terminal_run_observer
        self._personality_capacity_provider = personality_capacity_provider
        self._information_control = information_control
        self._logical_work_threads = logical_work_threads
        self._information_adapter = information_adapter
        self._execution_ready: Callable[[InboundEvent, str], bool] | None = None
        self._capture_model_snapshot = capture_model_snapshot
        self._native_response_delivery_closer = native_response_delivery_closer
        self._formal_task_scheduling = (
            formal_task_scheduling or InMemoryFormalTaskSchedulingRepository()
        )

        self._lock = threading.RLock()
        self._response_publish_lock = threading.Lock()
        self._response_delivery = response_delivery or ResponseDeliveryService(
            InMemoryResponseOutboxRepository(
                max_pending=self.config.output_queue_size,
                scheduling_key_for_run=lambda run_id: self._repository.get(run_id).scheduling_key,
            )
        )
        self._lifecycle_status = HubLifecycleStatus.INITIALIZED
        self._generation = 0
        self._coordinator: RunCoordinator | None = None
        self._started_components: list[ManagedRuntimeComponent] = []
        self._started_event_sources: list[RuntimeEventSource] = []
        self._optional_start_failures: dict[str, str] = {}
        self._suppressed_event_sources: dict[str, str] = {}
        self._logical_work_threads_active = logical_work_threads is not None
        self._bootstrap_effects_gate: BootstrapEffectsGate | None = None
        self._bootstrap_progress: BootstrapProgressSink | None = None
        self._effects_activation_started = False
        self._effects_activation_failure: str | None = None
        self._interaction_expiry_stop = threading.Event()
        self._interaction_expiry_thread: threading.Thread | None = None

    @property
    def bootstrap_effects_gate_enforced(self) -> bool:
        return self._bootstrap_effects_gate is not None

    def bind_execution_readiness(
        self, ready: Callable[[InboundEvent, str], bool]
    ) -> None:
        with self._lock:
            if self._lifecycle_status != HubLifecycleStatus.INITIALIZED:
                raise HubRuntimeError(
                    HUB_RUNTIME_START_FAILED,
                    "Execution readiness must be bound before runtime start.",
                )
            self._execution_ready = ready

    def notify_execution_readiness(self) -> None:
        with self._lock:
            coordinator = self._coordinator
        if coordinator is not None:
            coordinator.notify_execution_readiness()

    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None:
        with self._lock:
            if self._lifecycle_status != HubLifecycleStatus.INITIALIZED:
                raise HubRuntimeError(
                    HUB_RUNTIME_START_FAILED,
                    "Bootstrap contracts must be bound before runtime start.",
                )
            effects_gate.require_closed()
            self._bootstrap_effects_gate = effects_gate
            self._bootstrap_progress = progress

    @property
    def lifecycle_status(self) -> HubLifecycleStatus:
        with self._lock:
            return self._lifecycle_status

    def begin_personality_model_switch(self) -> None:
        with self._lock:
            coordinator = self._coordinator
            if (
                self._lifecycle_status != HubLifecycleStatus.RUNNING
                or coordinator is None
            ):
                return
        coordinator.begin_personality_model_switch(
            timeout_seconds=self.config.personality_switch_drain_timeout_seconds
        )

    def finish_personality_model_switch(self) -> None:
        with self._lock:
            coordinator = self._coordinator
        if coordinator is not None:
            coordinator.finish_personality_model_switch()

    @property
    def generation(self) -> int:
        with self._lock:
            return self._generation

    def start(self, *, shared_effects_receipt: str | None = None) -> None:
        with self._lock:
            if self._lifecycle_status == HubLifecycleStatus.RUNNING:
                return
            if self._lifecycle_status in {
                HubLifecycleStatus.STARTING,
                HubLifecycleStatus.STOPPING,
            }:
                raise HubRuntimeError(
                    HUB_RUNTIME_START_FAILED,
                    "Beichen Hub lifecycle transition is already in progress.",
                    retryable=True,
                )
            self._lifecycle_status = HubLifecycleStatus.STARTING
            started: list[ManagedRuntimeComponent] = []
            started_sources: list[RuntimeEventSource] = []
            coordinator: RunCoordinator | None = None
            self._optional_start_failures = {}
            self._suppressed_event_sources = {}
            try:
                self._require_start_effects_state(shared_effects_receipt)
                for component in self._components:
                    self._advance_bootstrap(
                        "runtime.component.starting",
                        component=component.component_name,
                    )
                    try:
                        component.start()
                    except Exception as exc:
                        if component.component_name in self._optional_component_names:
                            self._record_optional_start_failure(component, exc)
                            continue
                        setattr(
                            exc,
                            "beichen_start_component",
                            type(component).__name__,
                        )
                        raise
                    started.append(component)
                    self._advance_bootstrap(
                        "runtime.component.ready",
                        component=component.component_name,
                    )
                self._expire_waiting_interactions()
                self._reconcile_terminal_responses()
                self._reconcile_waiting_responses()
                logical_work_threads = self._logical_work_threads
                if (
                    logical_work_threads is not None
                    and self._logical_work_threads_available is not None
                ):
                    try:
                        available = bool(self._logical_work_threads_available())
                    except Exception as exc:
                        available = False
                        self._observe(
                            {
                                "event": "runtime.logical_work_threads_probe_failed",
                                "exception_type": type(exc).__name__,
                            }
                        )
                    if not available:
                        logical_work_threads = None
                self._logical_work_threads_active = logical_work_threads is not None
                degraded_profile = (
                    self._logical_work_threads is not None
                    and not self._logical_work_threads_active
                )
                generation = self._generation + 1
                self._require_start_effects_state(shared_effects_receipt)
                coordinator = RunCoordinator(
                    generation=generation,
                    config=self.config,
                    repository=self._repository,
                    processor=self._processor,
                    confirmation_policy=self._confirmation_policy,
                    publish_response=self._publish_response,
                    observer=self._observer,
                    recorder=self._recorder,
                    terminal_run_observer=self._terminal_run_observer,
                    personality_capacity_provider=(
                        self._personality_capacity_provider
                    ),
                    information_control=self._information_control,
                    logical_work_threads=logical_work_threads,
                    resume_runnable=not degraded_profile,
                    effects_gate=self._bootstrap_effects_gate,
                    bootstrap_progress=self._bootstrap_progress,
                    information_adapter=self._information_adapter,
                    formal_task_scheduling=self._formal_task_scheduling,
                    execution_ready=self._execution_ready,
                    capture_model_snapshot=self._capture_model_snapshot,
                )
                coordinator.start()
                self._generation = generation
                self._coordinator = coordinator
                self._started_components = started
                self._lifecycle_status = HubLifecycleStatus.RUNNING
                self._observe({"event": "runtime.started"})
                self._start_interaction_expiry_maintenance()
                if self._bootstrap_effects_gate is None:
                    for source in self._event_sources:
                        if self._start_event_source(source):
                            started_sources.append(source)
                    self._started_event_sources = started_sources
                else:
                    self._require_start_effects_state(shared_effects_receipt)
                    self._advance_bootstrap("runtime.prepared_awaiting_grant")
            except Exception as exc:
                self._stop_interaction_expiry_maintenance()
                for source in reversed(started_sources):
                    try:
                        source.stop()
                    except Exception:
                        pass
                if coordinator is not None:
                    try:
                        coordinator.stop(graceful_timeout_seconds=0)
                    except Exception:
                        pass
                for component in reversed(started):
                    try:
                        component.stop()
                    except Exception as stop_exc:
                        self._observe(
                            {
                                "event": "component.rollback_failed",
                                "component_name": component.component_name,
                                "exception_type": type(stop_exc).__name__,
                                "exception_message": str(stop_exc),
                            }
                        )
                self._started_components = []
                self._started_event_sources = []
                self._coordinator = None
                self._lifecycle_status = HubLifecycleStatus.FAILED
                self._observe(
                    {
                        "event": "runtime.start_failed",
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )
                raise HubRuntimeError(
                    HUB_RUNTIME_START_FAILED,
                    "Beichen Hub failed to start.",
                ) from exc

    def _require_start_effects_state(self, shared_effects_receipt: str | None) -> None:
        gate = self._bootstrap_effects_gate
        if shared_effects_receipt is None:
            if gate is not None:
                gate.require_closed()
        else:
            snapshot = gate.snapshot() if gate is not None else None
            if snapshot is None or snapshot.state != "open" or snapshot.receipt_sha256 != shared_effects_receipt:
                raise HubRuntimeError(HUB_RUNTIME_START_FAILED, "The shared bootstrap grant is not current.")

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None:
        gate = self._bootstrap_effects_gate
        if gate is None:
            raise HubRuntimeError(
                HUB_RUNTIME_START_FAILED,
                "Bootstrap effects gate is not configured.",
            )
        with self._lock:
            if self._lifecycle_status != HubLifecycleStatus.RUNNING:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub is not prepared for effects activation.",
                    retryable=True,
                )
            coordinator = self._coordinator
            if coordinator is None:
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub coordinator is unavailable.",
                    retryable=True,
                )
            if self._effects_activation_failure is not None:
                raise HubRuntimeError(
                    HUB_RUNTIME_START_FAILED,
                    self._effects_activation_failure,
                )
            if self._effects_activation_started and gate.snapshot().state == "open":
                return
            self._effects_activation_started = True

        gate.grant(receipt_sha256)
        coordinator.activate_effects()
        started_sources: list[RuntimeEventSource] = []
        source: RuntimeEventSource | None = None
        try:
            for source in self._event_sources:
                self._advance_bootstrap(
                    "runtime.event_source.starting",
                    component=source.component_name,
                )
                if self._start_event_source(source):
                    started_sources.append(source)
                self._advance_bootstrap(
                    (
                        "runtime.event_source.disabled"
                        if source.component_name in self._suppressed_event_sources
                        else
                        "runtime.event_source.degraded"
                        if source.component_name in self._optional_start_failures
                        else "runtime.event_source.ready"
                    ),
                    component=source.component_name,
                )
            coordinator.enable_ingress()
        except Exception as exc:
            with self._lock:
                self._started_event_sources = started_sources
                self._effects_activation_failure = type(exc).__name__
            self._observe(
                {
                    "event": "runtime.effects_activation_failed",
                    "component_name": (
                        source.component_name if source is not None else "unknown"
                    ),
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
            raise HubRuntimeError(
                HUB_RUNTIME_START_FAILED,
                "Beichen Hub effects activation failed after grant.",
            ) from exc
        with self._lock:
            self._started_event_sources = started_sources
        self._advance_bootstrap("runtime.effects_ready")

    def _start_event_source(self, source: RuntimeEventSource) -> bool:
        if (
            not self._logical_work_threads_active
            and source.component_name
            in self._event_source_names_requiring_logical_work_threads
        ):
            self._suppressed_event_sources[source.component_name] = (
                "logical_work_threads_unavailable"
            )
            self._observe(
                {
                    "event": "runtime.event_source_suppressed",
                    "component_name": source.component_name,
                    "reason": "logical_work_threads_unavailable",
                }
            )
            return False
        try:
            source.start(
                submit_event=self.submit_event,
                get_run=self.get_run,
            )
            return True
        except Exception as exc:
            if source.component_name not in self._optional_event_source_names:
                raise
            self._record_optional_start_failure(source, exc)
            return False

    def _record_optional_start_failure(
        self,
        owner: ManagedRuntimeComponent | RuntimeEventSource,
        exc: Exception,
    ) -> None:
        try:
            owner.stop()
        except Exception as stop_exc:
            self._observe(
                {
                    "event": "runtime.optional_owner_stop_failed",
                    "component_name": owner.component_name,
                    "exception_type": type(stop_exc).__name__,
                }
            )
        self._optional_start_failures[owner.component_name] = type(exc).__name__
        self._observe(
            {
                "event": "runtime.optional_owner_degraded",
                "component_name": owner.component_name,
                "exception_type": type(exc).__name__,
            }
        )
        self._advance_bootstrap(
            "runtime.optional_owner.degraded",
            component=owner.component_name,
            detail={"exception_type": type(exc).__name__},
        )

    def stop(self) -> None:
        if self._bootstrap_effects_gate is not None:
            self._bootstrap_effects_gate.cancel()
        with self._lock:
            if self._lifecycle_status == HubLifecycleStatus.STOPPED:
                return
            if self._lifecycle_status == HubLifecycleStatus.STOPPING:
                return
            if self._lifecycle_status == HubLifecycleStatus.INITIALIZED:
                self._lifecycle_status = HubLifecycleStatus.STOPPED
                return
            coordinator = self._coordinator
            self._lifecycle_status = HubLifecycleStatus.STOPPING

        source_errors: list[tuple[str, Exception]] = []
        self._stop_interaction_expiry_maintenance()
        for source in reversed(self._started_event_sources):
            try:
                source.stop()
            except Exception as exc:
                source_errors.append((source.component_name, exc))
                self._observe(
                    {
                        "event": "event_source.stop_failed",
                        "component_name": source.component_name,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )

        timed_out = False
        if coordinator is not None:
            timed_out = coordinator.stop(
                graceful_timeout_seconds=(self.config.graceful_shutdown_timeout_seconds)
            )

        component_errors: list[tuple[str, Exception]] = []
        for component in reversed(self._started_components):
            try:
                component.stop()
            except Exception as exc:
                component_errors.append((component.component_name, exc))
                self._observe(
                    {
                        "event": "component.stop_failed",
                        "component_name": component.component_name,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )

        with self._lock:
            self._coordinator = None
            self._started_components = []
            self._started_event_sources = []
            self._lifecycle_status = (
                HubLifecycleStatus.FAILED
                if component_errors or source_errors
                else HubLifecycleStatus.STOPPED
            )
        self._observe(
            {
                "event": "runtime.stopped",
                "generation": self._generation,
                "graceful_timeout_exceeded": timed_out,
            }
        )
        if component_errors or source_errors:
            raise HubRuntimeError(
                HUB_RUNTIME_STOP_FAILED,
                "One or more Beichen Hub components failed to stop.",
            )

    def _advance_bootstrap(
        self,
        stage: str,
        *,
        component: str | None = None,
        detail: Mapping[str, str | int | bool | None] | None = None,
    ) -> None:
        if self._bootstrap_progress is not None:
            self._bootstrap_progress.advance(
                stage,
                component=component,
                detail=detail,
            )

    def submit_event(
        self,
        event: InboundEvent,
        *,
        continuation_source_run_id: RunId | None = None,
        _admitted_model_snapshot: RunModelSnapshot | None = None,
        _on_model_accepted: Callable[[SubmissionResult], None] | None = None,
    ) -> SubmissionResult:
        return self.submit_event_with_acceptance(
            event, on_accepted=_on_model_accepted, continuation_source_run_id=continuation_source_run_id,
            _admitted_model_snapshot=_admitted_model_snapshot,
        )

    def submit_event_with_acceptance(
        self,
        event: InboundEvent,
        on_accepted: Callable[[SubmissionResult], None] | None = None,
        *,
        continuation_source_run_id: RunId | None = None,
        _trusted_formal_task: FormalTaskReference | None = None,
        _trusted_managed_child: ManagedChildBinding | None = None,
        _trusted_workbench_feedback=None,
        _admitted_model_snapshot: RunModelSnapshot | None = None,
    ) -> SubmissionResult:
        if isinstance(event.payload, InteractionResponsePayload) and self._capture_model_snapshot is not None:
            self.admitted_model_snapshot(event.payload.run_id, interaction_id=event.payload.interaction_id)
        elif (_admitted_model_snapshot is None and self._capture_model_snapshot is not None
                and event.execution is not None and _trusted_managed_child is None
                and event.event_type != EventType.INTERACTION_RESPONSE):
            # Personality switching holds its selector lock while asking the
            # Runtime to drain. Read selectors before either scheduler lock.
            _admitted_model_snapshot = self._capture_model_snapshot()
        with self._lock:
            coordinator = self._coordinator
            if (
                self._lifecycle_status != HubLifecycleStatus.RUNNING
                or coordinator is None
            ):
                raise HubRuntimeError(
                    HUB_RUNTIME_NOT_RUNNING,
                    "Beichen Hub is not running.",
                    retryable=True,
                )
            if (
                self._logical_work_threads is not None
                and not self._logical_work_threads_active
                and self._degraded_ingress_predicate is not None
                and not self._degraded_ingress_predicate(event)
            ):
                raise HubRuntimeError(
                    HUB_RUNTIME_DEGRADED_INGRESS_DENIED,
                    "Only the minimal trusted ingress is available while cognition is degraded.",
                    retryable=True,
                )
            if self._recorder is not None:
                self._recorder.record_inbound_event(event)
            self._expire_waiting_interactions_if_running()
            return coordinator.submit(
                event,
                on_accepted=on_accepted,
                continuation_source_run_id=continuation_source_run_id,
                trusted_formal_task=_trusted_formal_task,
                trusted_managed_child=_trusted_managed_child,
                trusted_workbench_feedback=_trusted_workbench_feedback,
                admitted_model_snapshot=_admitted_model_snapshot,
            )

    def admitted_model_snapshot(
        self, run_id: RunId, *, interaction_id: str | None = None,
    ) -> RunModelSnapshot | None:
        with self._lock:
            coordinator = self._coordinator
        return coordinator.admitted_model_snapshot(run_id, interaction_id=interaction_id) if coordinator is not None else None

    def submit_formal_event(
        self,
        event: InboundEvent,
        *,
        task: FormalTaskReference,
        on_accepted: Callable[[SubmissionResult], None] | None = None,
        continuation_source_run_id: RunId | None = None,
    ) -> SubmissionResult:
        """Only the validated formal-submit service may issue this admission."""
        return self.submit_event_with_acceptance(
            event,
            on_accepted=on_accepted,
            continuation_source_run_id=continuation_source_run_id,
            _trusted_formal_task=task,
        )

    def submit_managed_child_event(
        self, event: InboundEvent, *, binding: ManagedChildBinding,
        on_accepted: Callable[[SubmissionResult], None] | None = None,
    ) -> SubmissionResult:
        """Host-only admission; it neither changes identity nor creates a queue."""
        return self.submit_event_with_acceptance(
            event, _trusted_managed_child=binding, on_accepted=on_accepted)

    def register_formal_task_dependency(
        self,
        parent_run_id: RunId,
        task: FormalTaskReference,
        *,
        generation: int,
    ) -> bool:
        with self._lock:
            coordinator = self._coordinator
            if self._lifecycle_status != HubLifecycleStatus.RUNNING or coordinator is None:
                return False
            return coordinator.register_formal_task_dependency(
                parent_run_id, task, generation=generation
            )

    def get_response(self, timeout: float | None = None) -> HubResponse:
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            delivery = self._response_delivery.claim_any(
                consumer_id="beichen.compat.get_response",
                lease_seconds=30,
            )
            if delivery is not None:
                result = self._response_delivery.ack(
                    delivery.response.response_id,
                    consumer_id=delivery.consumer_id,
                    lease_id=delivery.lease_id,
                )
                self._record_response_delivery_result(result)
                return delivery.response
            if deadline is not None and time.monotonic() >= deadline:
                raise queue.Empty
            time.sleep(0.01)

    def get_response_nowait(self) -> HubResponse:
        delivery = self._response_delivery.claim_any(
            consumer_id="beichen.compat.get_response_nowait",
            lease_seconds=30,
        )
        if delivery is None:
            raise queue.Empty
        result = self._response_delivery.ack(
            delivery.response.response_id,
            consumer_id=delivery.consumer_id,
            lease_id=delivery.lease_id,
        )
        self._record_response_delivery_result(result)
        return delivery.response

    def claim_responses(
        self,
        *,
        adapter: str,
        instance_id: str,
        consumer_id: str,
        limit: int = 1,
        lease_seconds: float | None = None,
        run_id: str | None = None,
        framework_route: str | None = None,
        framework_host_device_id: str | None = None,
        framework_host_source_ref: dict | None = None,
        framework_target_source_ref: dict | None = None,
        admission_timeout_seconds: float | None = None,
    ):
        return self._response_delivery.claim(
            adapter=adapter,
            instance_id=instance_id,
            consumer_id=consumer_id,
            limit=limit,
            lease_seconds=lease_seconds,
            run_id=run_id,
            **({"framework_route": framework_route} if framework_route is not None else {}),
            **({"framework_host_device_id": framework_host_device_id} if framework_host_device_id is not None else {}),
            **({"framework_host_source_ref":framework_host_source_ref} if framework_host_source_ref is not None else {}),
            **({"framework_target_source_ref":framework_target_source_ref} if framework_target_source_ref is not None else {}),
            **({"admission_timeout_seconds": admission_timeout_seconds} if admission_timeout_seconds is not None else {}),
        )

    def ack_response(
        self,
        response_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        output_modality=None,
    ):
        result = self._response_delivery.ack(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            output_modality=output_modality,
        )
        self._record_response_delivery_result(result)
        return result

    def save_response_preparation(self, response_id: str, *, consumer_id: str,
                                  lease_id: str, prepared_delivery: dict):
        return self._response_delivery.save_preparation(
            response_id, consumer_id=consumer_id, lease_id=lease_id,
            prepared_delivery=prepared_delivery,
        )

    def inspect_response(self, response_id: str):
        return self._response_delivery.inspect(response_id)

    def inspect_run_responses(self, run_id: str):
        return self._response_delivery.inspect_run(run_id)

    def close_native_conversation(self, run_id: str, *, reason_code: str) -> None:
        if reason_code not in NATIVE_RESPONSE_CLOSURE_REASONS:
            raise ValueError("native response closure reason is invalid")
        record = self._repository.get(run_id)
        if not is_native_default_run(record):
            raise ValueError("native conversation closure scope is invalid")
        self.cancel_run(run_id, reason=reason_code)
        self._close_native_response_delivery(run_id, reason_code=reason_code)

    def _close_native_response_delivery(self, run_id: str, *, reason_code: str) -> None:
        with self._response_publish_lock:
            if self._repository.get(run_id).native_response_closed_reason is not None:
                return
            if self._native_response_delivery_closer is not None:
                results = self._native_response_delivery_closer(run_id, reason_code)
            elif isinstance(self._repository, NativeResponseClosureExtension):
                self._repository.close_native_response_delivery(
                    run_id, reason_code=reason_code
                )
                results = self._response_delivery.close_native_run(
                    run_id, reason_code=reason_code, project=False
                )
            else:
                raise RuntimeError("native response lifecycle owner is unavailable")
        self._response_delivery.project_native_closure(results)
        self._observe({"event": "run.activity_changed"})
        for result in results:
            self._record_response_delivery_result(result)
        if self._terminal_run_observer is not None:
            try:
                self._terminal_run_observer(run_id)
            except Exception:
                pass

    def retry_native_terminal_response(self, run_id: str) -> bool:
        """A live consumer retries durable intent without waiting on a producer."""
        record = self._repository.get(run_id)
        intent = record.terminal_response_intent
        if (
            not is_native_default_run(record)
            or record.native_response_closed_reason is not None
            or intent is None
        ):
            return False
        try:
            self._publish_response(
                record.state.run_id,
                record.trigger_event,
                intent.kind,
                list(intent.items),
                intent.metadata,
                intent.emission_key,
                blocking=False,
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "run.native_terminal_response_retry_failed",
                    "run_id": run_id,
                    "exception_type": type(exc).__name__,
                }
            )
        return True

    def nack_response(
        self,
        response_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool,
        error_code: str | None = None,
        retry_delay_seconds: float = 0,
    ):
        result = self._response_delivery.nack(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=retryable,
            error_code=error_code,
            retry_delay_seconds=retry_delay_seconds,
        )
        self._record_response_delivery_result(result)
        return result

    def activity_snapshot(self) -> list[dict[str, str]]:
        from .activity_projection import activity_channels
        from .run_repository import ActivityRunRepositoryExtension

        with self._lock:
            running = self._lifecycle_status == HubLifecycleStatus.RUNNING
        if not running:
            return []
        if not isinstance(self._repository, ActivityRunRepositoryExtension):
            raise RuntimeError("activity snapshot repository unavailable")
        return activity_channels(self._repository.list_activity_records())

    def get_run(self, run_id: RunId) -> HubRunState:
        self._expire_waiting_interactions_if_running()
        return self._repository.get(run_id).state

    def get_run_record(self, run_id: RunId):
        """Return the correlated internal record for trusted producer adapters."""

        self._expire_waiting_interactions_if_running()
        return self._repository.get(run_id)

    def _admission_ack_repository(self) -> AdmissionAcknowledgementRepositoryExtension:
        if not isinstance(self._repository, AdmissionAcknowledgementRepositoryExtension):
            raise RuntimeError("admission acknowledgement repository unavailable")
        return self._repository

    def configure_admission_acknowledgements(self, resolver: AdmissionAckResolver) -> None:
        """Install a producer-owned pure classifier, never a caller-supplied policy."""
        self._admission_ack_repository().configure_admission_acknowledgements(resolver)

    def configure_workbench_feedback_admission(self,task_repository):
        from .agent_tasks.feedback_admission import WorkbenchFeedbackAdmissionVerifier
        configure=getattr(self._repository,"configure_workbench_feedback_verifier",None)
        if not callable(configure):raise RuntimeError("workbench feedback durable owner unavailable")
        return configure(WorkbenchFeedbackAdmissionVerifier(self._repository,task_repository))

    def prepare_workbench_feedback_admission(self,task,event):
        prepare=getattr(self._repository,"prepare_workbench_feedback_admission",None)
        if not callable(prepare):raise RuntimeError("workbench feedback durable owner unavailable")
        return prepare(task,event)

    def inspect_workbench_feedback_owner(self,task_id,owner_run_id):
        inspect=getattr(self._repository,"inspect_workbench_feedback_owner",None)
        if not callable(inspect):raise ValueError("workbench feedback durable owner is unavailable")
        return inspect(task_id,owner_run_id)

    def list_workbench_feedback_for_reproof(self,*,scope_key,limit=40,cursor=None):
        read=getattr(self._repository,"list_workbench_feedback_for_reproof",None)
        if not callable(read):raise ValueError("workbench feedback durable owner is unavailable")
        return read(scope_key=scope_key,limit=limit,cursor=cursor)

    def classify_legacy_admission_acknowledgements(
        self, *, limit: int = 128,
    ) -> AdmissionAckClassification:
        return self._admission_ack_repository().classify_legacy_admission_acknowledgements(limit=limit)

    def list_pending_admission_acknowledgements(
        self, *, scope_key: str, limit: int = 40, cursor: str | None = None,
    ) -> AdmissionAckPage:
        """Read durable input debt without triggering runs or expiring interactions."""
        return self._admission_ack_repository().list_pending_admission_acknowledgements(
            scope_key=scope_key, limit=limit, cursor=cursor,
        )

    def confirm_admission_acknowledgements(
        self, *, scope_key: str, confirmations: tuple[AdmissionAckConfirmation, ...],
    ) -> tuple[RunId, ...]:
        """Record only the authenticated transport's confirmed frozen subset."""
        return self._admission_ack_repository().confirm_admission_acknowledgements(
            scope_key=scope_key, confirmations=confirmations,
        )

    def inspect_admission_inventory(self, *, scope_key: str, limit: int = 4096) -> tuple[AdmissionAckRunInventory, ...]:
        if not isinstance(self._repository, AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission inventory repository unavailable")
        def read():
            with self._response_publish_lock:
                return self._repository.inspect_admission_inventory(scope_key=scope_key, limit=limit)
        coordinator = self._coordinator
        return read() if coordinator is None else coordinator.inspect_quiescent_admission_inventory(read)

    def has_admitted_protocol_evidence(self, *, scope_key: str) -> bool:
        """A durable protocol fact, not a no-debt or inactive-producer assertion."""
        if not isinstance(self._repository,AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission inventory repository unavailable")
        with self._response_publish_lock:
            return bool(self._repository.inspect_admission_inventory(scope_key=scope_key))

    def read_owner_admission_inventory(self, *,select=None,quiescent:bool=False):
        """Internal program-owned selector; never supplied by an RPC or model.

        Select only after the complete owner audit, under the original producer
        fence when requested. The selector must be pure, bounded and local.
        """
        if not isinstance(self._repository,AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission inventory repository unavailable")
        def read():
            with self._response_publish_lock:
                entries=self._repository.inspect_admission_inventory(scope_key=None)
                return entries if select is None else select(entries)
        coordinator=self._coordinator
        return coordinator.inspect_quiescent_admission_inventory(read) if quiescent and coordinator is not None else read()

    def audit_admission_inventory(self, *,record_selector,settlement_scope_keys,output_is_settled,
        candidate_event_prefixes,candidate_output_adapters,quiescent=True):
        if not isinstance(self._repository,AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission inventory repository unavailable")
        def read(active_run_ids=frozenset()):
            with self._response_publish_lock:
                return self._repository.audit_admission_inventory(record_selector=record_selector,
                    settlement_scope_keys=settlement_scope_keys,output_is_settled=output_is_settled,
                    candidate_event_prefixes=candidate_event_prefixes,candidate_output_adapters=candidate_output_adapters,
                    active_run_ids=active_run_ids)
        coordinator=self._coordinator
        return coordinator.inspect_quiescent_admission_inventory(read,reader_receives_active_ids=True) if quiescent and coordinator is not None else read()

    def list_admitted_for_reproof(self, *,scope_key:str,limit:int=40,cursor:str|None=None):
        if not isinstance(self._repository,AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission reproof repository unavailable")
        return self._repository.list_admitted_for_reproof(scope_key=scope_key,limit=limit,cursor=cursor)

    def inspect_admitted_record(self, *,scope_key:str,run_id:RunId) -> Any:
        if not isinstance(self._repository,AdmissionInventoryRepositoryExtension):
            raise RuntimeError("admission reproof repository unavailable")
        return self._repository.inspect_admitted_record(scope_key=scope_key,run_id=run_id)

    def list_waiting_run_records(self) -> tuple[Any, ...]:
        """Return durable waiting records to trusted delivery adapters."""

        if not isinstance(self._repository, WaitingRunRepositoryExtension):
            return ()
        self._expire_waiting_interactions_if_running()
        return self._repository.list_waiting()

    def cancel_run(
        self,
        run_id: RunId,
        *,
        reason: str = "user_cancelled",
    ) -> HubRunState:
        with self._lock:
            coordinator = self._coordinator
        if coordinator is not None:
            state = coordinator.cancel(run_id, reason=reason).state
        else:
            state = self._repository.cancel_if_active(run_id, reason).state
            if (
                state.status == HubRunStatus.CANCELLED
                and self._terminal_run_observer is not None
            ):
                try:
                    self._terminal_run_observer(str(state.run_id))
                except Exception:
                    pass
        if state.status == HubRunStatus.CANCELLED and is_native_default_run(
            self._repository.get(run_id)
        ):
            self._close_native_response_delivery(
                run_id,
                reason_code=(
                    reason
                    if reason in NATIVE_RESPONSE_CLOSURE_REASONS
                    else "native_conversation_cancelled"
                ),
            )
        self._observe({"event": "run.activity_changed"})
        return state

    def health(self) -> HubHealthSnapshot:
        self._expire_waiting_interactions_if_running()
        with self._lock:
            coordinator = self._coordinator
            lifecycle_status = self._lifecycle_status
            generation = self._generation
            components = tuple(self._components)
            event_sources = tuple(self._event_sources)
            optional_start_failures = dict(self._optional_start_failures)
            suppressed_event_sources = dict(self._suppressed_event_sources)
            logical_work_threads_configured = self._logical_work_threads is not None
            logical_work_threads_active = self._logical_work_threads_active
        try:
            status_counts = self._repository.status_counts()
        except Exception:
            status_counts = {status.value: 0 for status in HubRunStatus}
        component_health: dict[str, Any] = {}
        for component in components:
            try:
                component_health[component.component_name] = dict(component.health())
            except Exception as exc:
                component_health[component.component_name] = {
                    "status": "failed",
                    "error": type(exc).__name__,
                }
        for source in event_sources:
            try:
                component_health[source.component_name] = dict(source.health())
            except Exception as exc:
                component_health[source.component_name] = {
                    "status": "failed",
                    "error": type(exc).__name__,
                }
        for component_name, exception_type in optional_start_failures.items():
            component_health[component_name] = {
                **dict(component_health.get(component_name, {})),
                "status": "degraded",
                "diagnostic_code": "beichen.optional_owner_start_failed",
                "error": exception_type,
            }
        for component_name, reason in suppressed_event_sources.items():
            component_health[component_name] = {
                **dict(component_health.get(component_name, {})),
                "status": "disabled",
                "reason": reason,
            }
        if logical_work_threads_configured:
            component_health["logical_work_thread_runtime_binding"] = {
                "status": (
                    "healthy" if logical_work_threads_active else "degraded"
                ),
                "active": logical_work_threads_active,
                "resume_existing_runs": logical_work_threads_active,
                "ingress_profile": (
                    "normal" if logical_work_threads_active else "minimal_trusted"
                ),
            }
        try:
            delivery_health = dict(self._response_delivery.health())
        except Exception as exc:
            delivery_health = {
                "status": (
                    "stopped"
                    if lifecycle_status
                    in {
                        HubLifecycleStatus.INITIALIZED,
                        HubLifecycleStatus.STOPPED,
                    }
                    else "failed"
                ),
                "error": type(exc).__name__,
            }
        component_health["response_delivery"] = delivery_health
        return HubHealthSnapshot(
            lifecycle_status=lifecycle_status,
            generation=generation,
            accepting_events=coordinator.accepting if coordinator else False,
            queued_runs=coordinator.queued_count if coordinator else 0,
            active_runs=coordinator.active_count if coordinator else 0,
            waiting_runs=(
                status_counts[HubRunStatus.WAITING_FOR_INPUT.value]
                + status_counts[HubRunStatus.WAITING_FOR_CONFIRMATION.value]
            ),
            response_queue_size=int(delivery_health.get("pending", 0)),
            status_counts=status_counts,
            component_health=component_health,
        )

    def _publish_response(
        self,
        run_id: RunId,
        trigger_event: InboundEvent,
        kind: HubResponseKind,
        items: list[HubResponseItem],
        metadata: Mapping[str, Any] | None,
        emission_key: str | None,
        *,
        blocking: bool = True,
    ) -> HubResponse | None:
        record = self._repository.get(run_id)
        reply_target = trigger_event.reply_target or record.root_event.reply_target
        if reply_target is None:
            return None
        if is_speech_delivery_feedback(record.root_event):
            metadata = {**dict(metadata or {}), "automatic_speech_disabled": True}
        if not self._response_publish_lock.acquire(blocking=blocking):
            return None
        try:
            # Cancellation can commit after the producer resolves its reply
            # target. Recheck the durable local fence inside publication order.
            record = self._repository.get(run_id)
            if native_response_delivery_closed(record, reply_target):
                return None
            logical_payload = {
                "trigger_event_id": trigger_event.event_id,
                "kind": kind.value,
                "items": [item.model_dump(mode="json") for item in items],
                "metadata": dict(metadata or {}),
            }
            resolved_emission_key = emission_key or (
                f"auto:{trigger_event.event_id}:{canonical_json_hash(logical_payload)}"
            )
            response_id = response_id_for_emission(
                run_id,
                resolved_emission_key,
            )
            response = HubResponse(
                response_id=response_id,
                run_id=run_id,
                inbound_event_id=trigger_event.event_id,
                sequence=record.next_response_sequence,
                kind=kind,
                reply_target=reply_target,
                items=items,
                metadata=dict(metadata or {}),
            )
            publication = self._response_delivery.publish_for_run(
                self._repository,
                response,
                emission_key=resolved_emission_key,
            )
            if publication is None:
                return None
            response, inserted = publication
            if not inserted:
                return response
            try:
                self.live_conversation.publish_response(record, response)
            except Exception:
                # A display projection must not turn an already committed reply into failure.
                pass
            if self._recorder is not None:
                try:
                    self._recorder.record_response(response)
                except Exception as exc:
                    # The prepared trace observes a committed response; it is not delivery authority.
                    self._observe(
                        {
                            "event": "response.prepared_trace_failed",
                            "run_id": run_id,
                            "response_id": response.response_id,
                            "exception_type": type(exc).__name__,
                            "error_code": HUB_XINGSHI_TRACE_WRITE_FAILED,
                        }
                    )
            return response
        finally:
            self._response_publish_lock.release()

    def _reconcile_waiting_responses(self) -> None:
        if not isinstance(self._repository, WaitingRunRepositoryExtension):
            return
        try:
            waiting = self._repository.list_waiting()
        except Exception as exc:
            self._observe(
                {
                    "event": "run.interaction_reconcile_scan_failed",
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
            return
        for record in waiting:
            pending = record.state.pending_interaction
            if pending is None:
                self._observe(
                    {
                        "event": "run.interaction_reconcile_invalid",
                        "run_id": record.state.run_id,
                    }
                )
                continue
            if record.state.status == HubRunStatus.WAITING_FOR_INPUT:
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
            try:
                self._publish_response(
                    record.state.run_id,
                    record.trigger_event,
                    HubResponseKind.INTERACTION,
                    items,
                    None,
                    f"interaction:{pending.interaction_id}",
                )
            except Exception as exc:
                self._observe(
                    {
                        "event": "run.interaction_reconcile_failed",
                        "run_id": record.state.run_id,
                        "interaction_id": pending.interaction_id,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )

    def _start_interaction_expiry_maintenance(self) -> None:
        if self._interaction_expiry_thread is not None:
            return
        self._interaction_expiry_stop = threading.Event()
        thread = threading.Thread(
            target=self._interaction_expiry_loop,
            name="beichen-interaction-expiry",
            daemon=True,
        )
        self._interaction_expiry_thread = thread
        thread.start()

    def _stop_interaction_expiry_maintenance(self) -> None:
        thread = self._interaction_expiry_thread
        if thread is None:
            return
        self._interaction_expiry_stop.set()
        if thread is not threading.current_thread():
            thread.join(timeout=2)
        self._interaction_expiry_thread = None

    def _interaction_expiry_loop(self) -> None:
        while not self._interaction_expiry_stop.wait(0.5):
            try:
                self._expire_waiting_interactions()
            except Exception as exc:
                self._observe(
                    {
                        "event": "run.interaction_expiry_scan_failed",
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )

    def _expire_waiting_interactions_if_running(self) -> None:
        with self._lock:
            running = self._lifecycle_status == HubLifecycleStatus.RUNNING
        if running:
            self._expire_waiting_interactions()

    def _expire_waiting_interactions(self) -> None:
        if not isinstance(
            self._repository, WaitingRunRepositoryExtension
        ) or not isinstance(
            self._repository, TerminalResponseIntentWriterExtension
        ):
            return
        now = utc_now()
        expired_any = False
        for record in self._repository.list_waiting():
            pending = record.state.pending_interaction
            if (
                pending is None
                or pending.expires_at is None
                or pending.expires_at > now
            ):
                continue
            state = record.state.transition(HubRunStatus.TIMED_OUT, now=now)
            intent = TerminalResponseIntent(
                kind=HubResponseKind.ERROR,
                items=[
                    ResponseErrorItem(
                        code=HUB_INTERACTION_EXPIRED,
                        message="The pending interaction expired before a response was received.",
                        retryable=False,
                        details={"interaction_id": pending.interaction_id},
                    )
                ],
                metadata={"reason": "interaction_expired"},
                emission_key=f"terminal:interaction_expired:{pending.interaction_id}",
            )
            try:
                stored = self._repository.replace_state_with_terminal_intent(
                    record.state.run_id,
                    expected_revision=record.state.revision,
                    state=state,
                    terminal_response_intent=intent,
                )
            except HubRuntimeError:
                continue
            expired_any = True
            self._observe({"event": "run.activity_changed"})
            self._observe(
                {
                    "event": "run.interaction_expired",
                    "run_id": stored.state.run_id,
                    "interaction_id": pending.interaction_id,
                }
            )
            if self._terminal_run_observer is not None:
                try:
                    self._terminal_run_observer(str(stored.state.run_id))
                except Exception:
                    pass
        if expired_any:
            self._reconcile_terminal_responses()

    def _reconcile_terminal_responses(self) -> None:
        if not isinstance(
            self._repository,
            TerminalResponseIntentReaderExtension,
        ):
            return
        try:
            records = self._repository.list_terminal_response_intents()
        except Exception as exc:
            self._observe(
                {
                    "event": "run.terminal_response_reconcile_scan_failed",
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
            return
        for record in records:
            intent = record.terminal_response_intent
            if intent is None:
                continue
            try:
                self._publish_response(
                    record.state.run_id,
                    record.trigger_event,
                    intent.kind,
                    list(intent.items),
                    intent.metadata,
                    intent.emission_key,
                )
            except Exception as exc:
                self._observe(
                    {
                        "event": "run.terminal_response_reconcile_failed",
                        "run_id": record.state.run_id,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )

    def _observe(self, payload: dict[str, Any]) -> None:
        if self._observer is None:
            return
        try:
            self._observer({"component": "beichen.runtime", **payload})
        except Exception:
            return

    def _record_response_delivery_result(self, result: Any) -> None:
        if self._recorder is None or result.response is None:
            return
        try:
            record = self._repository.get(result.response.run_id)
            self._recorder.record_response_delivery_result(
                result,
                root_event=record.root_event,
                error_message=result.error_code,
                record_delivered_memory=self._information_control is None,
            )
        except Exception as exc:
            self._observe(
                {
                    "event": "response.delivery_memory_failed",
                    "response_id": result.response_id,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            )
