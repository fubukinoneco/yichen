"""Current-process production kernel and its static management configuration."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
import hmac
import secrets
import threading
import time
from typing import Any
from uuid import uuid4

from ..contracts import JobRequest, Operation, RouteRequest
from ..runtime import _claim_v2_owned_runtime
from .business_journal import BusinessJournal, RetentionProtection
from .budget import validate_child_enabled_budget_policy
from .task_runtime_budget import fixed_current_child_tranche
from .contracts import AgentExecutionOwner, TaskSubmitRequest, _thaw_json_containers
from .control_settings import ControlSettingsService
from .credential_store import CredentialStore
from .provider_management import ProviderCatalogAuthority
from .identity_contracts import AgentIdentity, AgentKind
from .managed_provider_wire import (
    ModelFacingAsset, ModelFacingChildGuidance, ModelFacingTaskFile,
    ModelFacingTaskState, ModelFacingWorkGuidance,
)
from .name_catalog import NamePool
from .standard_control_port import ControlCommandService
from .standard_port_contracts import StandardTaskDisplaySnapshot, StandardTaskSubmitRequest
from .task_runtime_provider import CurrentTaskProviderAdapter, CurrentProviderSubmissionState
from .task_runtime_state import (RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeTaskRegistry,
                                 RuntimeTaskStatus, RuntimeDataRef, RuntimeValueRef)
from .tools.registry import TaskToolEnvelopeRequest


@dataclass(frozen=True, slots=True)
class CurrentTaskProductionConfiguration:
    data_root: Path
    runtime_instance_ref: str
    settings_store: Any
    route_registry: Any
    policy_registry: Any
    tool_registry: Any
    projector_registry: Any
    budget_policy: Any
    name_catalog: Any
    title_resolver: Any
    origin_authenticator: Any
    child_coordination: Any


@dataclass(frozen=True, slots=True)
class _CurrentOcrAdmission:
    request: JobRequest
    timeout_ms: int


class CurrentTaskNamePoolExhausted(RuntimeError):
    pass


class _CurrentSettingsPort(ControlCommandService):
    """Reuse settings commands without constructing a legacy task resolver."""

    def __init__(self, settings, clock):
        self._control_settings, self._clock = settings, clock

    def dispatch(self, payload, *, caller):
        if payload.get("operation") not in {
            "llm.control.catalog", "llm.control.snapshot", "llm.control.apply",
            "llm.control.managed-catalog.get", "llm.control.managed-catalog.reconfigure",
        }:
            from .kernel import KernelDormantError
            raise KernelDormantError("legacy task commands are not a settings operation")
        return super().dispatch(payload, caller=caller)


class CurrentTaskProductionKernel:
    """Issued by the existing root broker; no ledger-backed execution services."""

    def __init__(
        self, *, composition, effect_queue, provider_runtime_plan, provider_routes,
        provider_runtime_host, control_plane_plan, standard_port_authority,
        web_runtime_plan=None, tool_backends=None, tool_backend_identity_authorities=None,
        provider_policy=None, _ticket=None,
    ):
        from .kernel import KernelConflictError, _consume_kernel_ticket
        from .provider_runtime_host import ProviderRuntimeHost, _provider_runtime_host_is_issued

        if not _consume_kernel_ticket(_ticket):
            raise KernelConflictError("current kernel requires the production issuer")
        if (type(composition) is not CurrentTaskProductionConfiguration or effect_queue is not None
                or type(provider_runtime_host) is not ProviderRuntimeHost
                or not _provider_runtime_host_is_issued(provider_runtime_host)
                or not provider_runtime_host._matches_prepared_plan(
                    data_root=composition.data_root, resource_root=provider_runtime_plan.resource_root,
                    model_asset_root=provider_runtime_plan.model_asset_root,
                    runtime_config=provider_runtime_plan.runtime_config,
                    channels_config=provider_runtime_plan.channels_config)):
            raise KernelConflictError("current kernel management graph is invalid")
        self.composition = composition
        self.configuration = composition
        self._phase = "constructed"
        self._application_condition = threading.Condition(threading.RLock())
        self._application_operation_count = 0
        self._stop_lock = threading.RLock()
        self._dispatch_lock = threading.RLock()
        self._current_tasks = RuntimeTaskRegistry()
        self._current_provider_executor = None
        self._current_tool_runtime = None
        self._provider_runtime_host = provider_runtime_host
        self._provider_runtime_plan = provider_runtime_plan
        self._provider_runtime = provider_runtime_host._runtime
        self._provider_routes = tuple(provider_routes)
        self._control_plane_plan = control_plane_plan
        self._web_runtime_plan = web_runtime_plan
        self._standard_port_authority = standard_port_authority
        self._managed_tool_backends = dict(tool_backends or {})
        self._managed_tool_authorities = dict(tool_backend_identity_authorities or {})
        self._consumed_dispatches = set()
        self._ocr_admissions = {}
        self._admitted_settings = {}
        self._admitted_routes = {}
        self._admitted_provider_routes = {}
        self._task_tool_attachments = {}
        self._task_tool_overlays = {}
        self._provider_config_lock = threading.RLock()
        self._input_admission = threading.local()
        self.consultation_available = False
        self._names = {}
        self._name_clock = ""
        self._name_counter = 0
        self._web_services = None
        self._maintenance_stop = threading.Event()
        self._maintenance_thread = None
        self.retention_last_error = None
        self._retirement_capability = object()
        self._clock = lambda: time.time_ns() // 1_000_000
        self._now = lambda: datetime.now(timezone.utc)
        self.journal = self.artifact_store = self.coordinator = None
        self.responsibility_observer = None

        def settings_preflight(settings):
            validate_child_enabled_budget_policy(
                composition.budget_policy,
                child_slots_per_main=settings.child_slots_per_main if settings.allowed_child_model_refs else 0,
            )

        self.control_settings = ControlSettingsService(
            composition.settings_store, control_plane_plan.model_options,
            composition.name_catalog, settings_preflight=settings_preflight,
        )
        self.credential_store = CredentialStore(control_plane_plan.config_dir)
        self.credential_store.initialize()
        self._provider_catalog_identity = None

    def _activation_is_open(self):
        return self._phase == "activating"

    def _activate(self):
        from .kernel import WorkbenchV2ProductionKernel
        from .task_runtime_artifacts import CurrentTaskArtifactStore, CurrentToolSourceMaterializer
        from .task_runtime_coordinator import CurrentTaskCoordinator
        from .task_runtime_ports import CurrentTaskPortService, CurrentControlPortService
        from .task_runtime_history import CurrentTaskHistoryPort
        from .task_runtime_tools import CurrentTaskToolRuntime, CurrentToolProjector
        from .task_runtime_web import bind_current_web_services
        from .tools.descriptors import ToolAvailabilityState

        self._phase = "activating"
        self._standard_port_authority._bind_kernel(self)
        self._provider_runtime_host._start_for_kernel(self, self._provider_routes)
        _claim_v2_owned_runtime(self._provider_runtime, self, "provider")
        self._current_provider_executor = CurrentTaskProviderAdapter(kernel=self, host=self._provider_runtime_host)
        self._current_provider_executor.bind()
        self.journal = BusinessJournal(self.configuration.data_root / "business-history")
        self.artifact_store = CurrentTaskArtifactStore(
            directory=self.configuration.data_root / "current-artifacts", registry=self._current_tasks,
        )
        self._current_tool_runtime = CurrentTaskToolRuntime(
            kernel=self, registry=self._current_tasks, backends=self._managed_tool_backends,
            projector=CurrentToolProjector(), artifact_store=self.artifact_store,
            authority_map=self._managed_tool_authorities, clock=self._clock,
        )
        self._current_tool_runtime._materializer = CurrentToolSourceMaterializer(
            artifact_store=self.artifact_store, runtime=self._current_tool_runtime,
        )
        if self._web_runtime_plan is not None and self._web_runtime_plan.availability is ToolAvailabilityState.AVAILABLE:
            self._web_services = WorkbenchV2ProductionKernel._build_managed_web_services(self)
            bind_current_web_services(
                runtime=self._current_tool_runtime,
                descriptors=self.configuration.tool_registry.management_snapshot.descriptors,
                search_service=self._web_services[0], open_service=self._web_services[1],
            )
        self.coordinator = CurrentTaskCoordinator(
            kernel=self, registry=self._current_tasks, provider=self._current_provider_executor,
            tools=self._current_tool_runtime, journal=self.journal,
            spec_factory=self.build_current_task_spec, child_spec_factory=self.build_current_child_spec,
            clock=self._now,
            max_active_tasks=self.configuration.settings_store.load().active_main_slots,
        )
        from .task_runtime_responsibility import CurrentResponsibilityObserver
        self.responsibility_observer = CurrentResponsibilityObserver(self._current_tool_runtime)
        self.configuration.child_coordination.backend.bind_current(self.coordinator)
        self._history_port = CurrentTaskHistoryPort(journal=self.journal,
            legacy_data_root=self.configuration.data_root, clock=self._now)
        self.task_port_service = CurrentTaskPortService(
            coordinator=self.coordinator, authenticate_origin=self.configuration.origin_authenticator.authenticate,
            history_port=self._history_port,
            clock=self._now,
        )
        self.control_port_service = CurrentControlPortService(
            coordinator=self.coordinator, task_port=self.task_port_service,
            settings_port=_CurrentSettingsPort(self.control_settings, self._clock),
            authenticate_caller=self._authenticate_control_caller, journal=self.journal,
            control_settings=self.control_settings, provider_health=self._provider_runtime.health,
            timing_capture_arm=self.arm_timing_capture,
            timing_capture_reader=self.coordinator.timing_capture.snapshot,
        )
        # Historical protection is a passive startup read, never task admission.
        self._history_port.retention_protection()
        self._phase = "active"
        self._maintain_retention()
        self._maintenance_thread = threading.Thread(target=self._retention_loop,
            name="current-task-retention", daemon=True)
        self._maintenance_thread.start()

    def _retention_loop(self):
        while not self._maintenance_stop.wait(60 * 60):
            self._maintain_retention()

    def _maintain_retention(self):
        try:
            # The same order is used when admission allocates a managed name.
            with self.coordinator._lock, self._dispatch_lock:
                now = self._now()
                self.coordinator.prune_expired(now)
                current = self.coordinator.retention_protection()
                history = self._history_port.retention_protection()
                infrastructure = frozenset(self._ocr_admissions)
                protection = RetentionProtection(
                    current.active_root_ids | infrastructure,
                    current.unresolved_root_ids | history.unresolved_root_ids | infrastructure,
                    current.unacknowledged_root_ids | history.unacknowledged_root_ids | infrastructure,
                )
                protected = set(self._history_port.retained_execution_ids(now=now))
                protected.update(self._history_port.protected_execution_ids())
                protected.update(infrastructure)
                protected.update(session.spec.execution_id for session in self.coordinator.sessions())
                self.journal.cleanup(now=now, protection=protection)
                self.artifact_store.cleanup(now=now, protected_execution_ids=frozenset(protected))
                self.retention_last_error = None
        except Exception as error:
            # Retain cleanup failure on the kernel for diagnostic reads. The
            # next low-frequency pass can retry without losing live authority.
            self.retention_last_error = type(error).__name__

    def _authenticate_control_caller(self, caller):
        from .kernel import KernelDormantError
        if not any(caller is grant for grant in self._standard_port_authority._control_grants.values()):
            raise KernelDormantError("control caller has no issued registration")
        return True

    def arm_timing_capture(self, *, window_ms, profile_mode, execution_id=None):
        capture = self.coordinator.timing_capture
        if execution_id is None:
            return capture.arm_next_task(window_ms=window_ms, profile_mode=profile_mode)
        return capture.arm_task(execution_id, window_ms=window_ms, profile_mode=profile_mode)

    def release_acknowledged_inputs(self, session):
        """Release only a current root's inputs after delivery and responsibility end."""
        if not session.acknowledgements:
            return False
        return self.release_retired_root_inputs(session)

    def release_retired_root_inputs(self, session):
        """Provider input copies are not seven-day business artifacts."""
        execution_id = session.spec.execution_id
        if self.coordinator.get(execution_id) is not session:
            raise RuntimeError("input release requires an exact current task session")
        if (session.spec.parent_execution_id is not None
                or any(not member.done.is_set() or member.owner.snapshot().status is not RuntimeTaskStatus.RETIRED
                       for member in self.coordinator.sessions() if member.spec.root_execution_id == execution_id)):
            return False
        self._provider_runtime_host.release_managed_inputs(execution_id)
        self._release_task_tool_attachment(execution_id)
        return True

    def _release_task_tool_attachment(self, execution_id):
        with self._dispatch_lock:
            attachment = self._task_tool_attachments.get(execution_id)
        if attachment is not None and attachment._release(self, execution_id):
            with self._dispatch_lock:
                if self._task_tool_attachments.get(execution_id) is attachment:
                    self._task_tool_attachments.pop(execution_id)
                    self._task_tool_overlays.pop(execution_id, None)

    def _current_task_tool_bundle(self, execution_id):
        session = self.coordinator.get(execution_id)
        if session is None:
            raise ValueError("temporary tool lookup requires an admitted execution")
        with self._dispatch_lock:
            overlay = self._task_tool_overlays.get(session.spec.root_execution_id)
            return None if overlay is None else overlay.bundle

    @contextmanager
    def _application_operation_scope(self):
        from .kernel import KernelDormantError
        with self._application_condition:
            if self._phase != "active":
                raise KernelDormantError("current kernel is not accepting application operations")
            self._application_operation_count += 1
        try:
            yield
        finally:
            with self._application_condition:
                self._application_operation_count -= 1
                self._application_condition.notify_all()

    @property
    def system_release_ready(self):
        return self._phase == "active"

    def reconfiguration_live_task_count(self):
        # Retirement already requires terminal, attempt, child-delivery, and
        # budget responsibility to be settled; retained history is not live.
        return sum(snapshot.status is not RuntimeTaskStatus.RETIRED
                   for snapshot in self._current_tasks.snapshots())

    def startup(self, **kwargs):
        from .admission import B04StartupRecoveryResult
        if kwargs:
            raise ValueError("current startup does not accept execution recovery inputs")
        return B04StartupRecoveryResult(
            startup_state="handoff_complete", retention_record_ids=(), finalizations=(),
            live_inventory_execution_ids=(), mutable_task_execution_ids=(),
            pending_mutable_task_execution_ids=(), startup_blockers=(), admission_responses=(),
            scheduler=None, leases=(), completed_recovery_phases=(),
        )

    def _owns_current_tool_runtime(self, runtime):
        from .kernel import _kernel_is_issued
        return bool(_kernel_is_issued(self) and self._phase in {"activating", "active", "stopping"}
                    and self._current_tool_runtime is runtime and runtime._kernel is self
                    and runtime._registry is self._current_tasks)

    def _authorize_current_tool_scope(self, runtime, owner, envelope, agent_owner):
        if not self._owns_current_tool_runtime(runtime) or self.coordinator is None:
            return False
        execution_id = owner.snapshot().version.execution_id
        session = self.coordinator.get(execution_id)
        return bool(session is not None and self._current_tasks.get(execution_id) is owner
                    and session.spec.envelope is envelope and session.spec.agent_owner is agent_owner)

    def _consume_provider_dispatch(self, executor, owner, token, request):
        if (executor is not self._current_provider_executor or self._phase != "active"
                or self._current_tasks.get(token.execution_id) is not owner
                or token.kind is not RuntimeAttemptKind.MODEL
                or request.job_id != token.execution_id or request.step_id != token.attempt_id):
            return False
        with self._dispatch_lock, owner._lock:
            snapshot = owner.snapshot()
            attempt = owner.attempt(token)
            key = (token.owner_epoch, token.execution_id, token.attempt_id)
            if (snapshot.status is not RuntimeTaskStatus.ACTIVE or snapshot.cancel_ref is not None
                    or attempt.token is not token or attempt.status is not RuntimeAttemptStatus.DISPATCHED
                    or key in self._consumed_dispatches):
                return False
            admitted_route = self._admitted_routes.get(token.execution_id)
            if admitted_route is None:
                infrastructure = self._ocr_admissions.get(token.execution_id)
                if infrastructure is None or infrastructure[0].request != request or infrastructure[1] is not owner:
                    return False
            elif any(getattr(request, key) != value for key, value in admitted_route):
                return False
            if not self._provider_credentials_current(request):
                return False
            self._consumed_dispatches.add(key)
            return True

    def retire_current_task(self, execution_id, owner):
        """Drop dispatch authority indexes only after the real owner retires."""
        if (self._current_tasks.get(execution_id) is not owner
                or owner.snapshot().status is not RuntimeTaskStatus.RETIRED):
            raise RuntimeError("current task authority cannot be discarded before retirement")
        with self._dispatch_lock:
            self._consumed_dispatches = {key for key in self._consumed_dispatches if key[1] != execution_id}
            self._admitted_settings.pop(execution_id, None)
            self._admitted_routes.pop(execution_id, None)
            self._admitted_provider_routes.pop(execution_id, None)
            self._names.pop(execution_id, None)

    def _provider_credentials_current(self, request):
        frozen = self._admitted_provider_routes.get(request.job_id)
        registration = frozen[0] if frozen is not None else next((item for item in self._provider_routes
            if all(getattr(request, key) == getattr(item.private_route_binding, key)
                   for key in ("channel_id", "model_id", "definition_fingerprint"))), None)
        if registration is None:
            return False
        binding = registration.private_route_binding
        channel = frozen[1] if frozen is not None else next((item for item in self._provider_runtime._channels_config.channels
                        if item.channel_id == binding.channel_id), None)
        if channel is None or not channel.enabled:
            return False
        if binding.credential_ref is None:
            return channel.auth_kind == "none" and not channel.api_key
        try:
            projection = self.credential_store.describe_ref(binding.credential_ref)
            secret = self.credential_store.resolve_for_provider(binding.credential_ref,
                expected_generation=binding.credential_generation).get_secret_value()
        except Exception:
            return False
        return (channel.auth_kind == "bearer" and projection.credential_present
                and projection.generation == binding.credential_generation
                and hmac.compare_digest(secret.encode("utf-8"), channel.api_key.encode("utf-8")))

    def current_provider_channel_snapshot(self, request):
        frozen = self._admitted_provider_routes.get(request.job_id)
        if frozen is None:
            return None  # Infrastructure OCR uses its independently admitted route.
        registration, channel = frozen
        if any(getattr(request, key) != getattr(registration.private_route_binding, key)
               for key in ("channel_id", "model_id", "definition_fingerprint")):
            raise RuntimeError("provider request differs from its admitted route")
        return channel.model_copy(deep=True)

    def publish_provider_catalog(self, *, channels, registrations, model_options, catalog_identity):
        """Serialize new main/child admissions with one provider-only publication."""
        with self._provider_config_lock:
            if self._phase != "active":
                raise RuntimeError("provider catalog requires a running kernel")
            self._provider_runtime_host._publish_for_kernel(self, channels, registrations)
            self._provider_routes = registrations
            self.control_settings._model_options = model_options
            self._provider_catalog_identity = catalog_identity

    def execute_ocr_chat_forward(self, *, route, payload, cancellation):
        from ..ocr_chat_forward import execute_ocr_chat_forward

        return execute_ocr_chat_forward(
            payload, cancellation,
            data_root=self._control_plane_plan.config_dir.parent,
            asset_manager=self._provider_runtime_host._asset_manager,
            chat_executor=lambda request, timeout_ms, cancelled: self.execute_ocr_chat_inline(
                route=route, request=request, timeout_ms=timeout_ms, cancellation=cancelled,
            ),
        )

    def execute_ocr_chat_inline(self, *, route, request, timeout_ms, cancellation):
        """Explicit OCR-manager work, not a fabricated standard task session."""
        from .steps import FrozenRouteSnapshot

        if (type(route) is not FrozenRouteSnapshot or type(request) is not JobRequest
                or request.operation is not Operation.CHAT or "vision_input" not in request.required_capabilities
                or type(timeout_ms) is not int or timeout_ms < 1
                or not isinstance(cancellation, threading.Event)
                or not request.job_id.startswith("ocr-forward-") or request.step_id != "extract"):
            raise ValueError("OCR infrastructure request is incomplete")
        registration = next((item for item in self._provider_routes if item.route == route), None)
        if registration is None:
            raise ValueError("OCR infrastructure route is not registered")
        binding = registration.private_route_binding
        if any(getattr(request, key) != getattr(binding, key)
               for key in ("channel_id", "model_id", "definition_fingerprint")):
            raise ValueError("OCR infrastructure request changed its registered route")
        self._current_provider_executor.resolve_route(RouteRequest(
            channel_id=request.channel_id, model_id=request.model_id, operation=request.operation,
            definition_fingerprint=request.definition_fingerprint,
            required_capabilities=request.required_capabilities,
        ))
        with self._dispatch_lock:
            if request.job_id in self._ocr_admissions:
                raise ValueError("OCR infrastructure attempt is single-use")
            admission = _CurrentOcrAdmission(request, timeout_ms)
            owner = self._current_tasks.admit(execution_id=request.job_id,
                command_id="ocr-admit:" + request.job_id, admission=RuntimeValueRef("ocr-manager", admission))
            writer = self.journal.create_root(request.job_id)
            token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim",
                attempt_id=request.step_id, kind=RuntimeAttemptKind.MODEL,
                request_ref=RuntimeDataRef("ocr-manager-input")).attempt
            self._ocr_admissions[request.job_id] = (admission, owner, token, writer)
        boundary = {"request": False, "response": False}

        def append(kind, payload):
            writer.append(kind=kind, execution_id=request.job_id, event_id=uuid4().hex,
                          timestamp=self._now(), payload=payload, attempt_id=token.attempt_id)

        def observe(kind, payload):
            append(kind, payload)
            if kind == "model_request":
                boundary["request"] = True
            elif payload.get("status_code") is not None:
                boundary["response"] = True

        append("task_admitted", {"infrastructure": "ocr-manager", "timeout_ms": timeout_ms,
                                 "recoverable": False})
        if cancellation.is_set():
            owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("ocr-manager-cancelled"))
            owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                                   terminal_ref=RuntimeDataRef("ocr-not-started"))
            raise RuntimeError("llm.workbench.ocr.cancelled")
        owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token)
        started = time.monotonic()
        cancel_code = None
        try:
            self._current_provider_executor.submit(owner, token, request, wire_observer=observe)
            while True:
                if cancel_code is None and (cancellation.is_set() or time.monotonic() - started >= timeout_ms / 1000):
                    cancel_code = ("llm.workbench.ocr.cancelled" if cancellation.is_set()
                                   else "llm.workbench.ocr.chat_forward_timed_out")
                    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef(cancel_code))
                    self._current_provider_executor.cancel(owner, token)
                result = self._current_provider_executor.wait(owner, token, timeout_seconds=0.25)
                if result.get("physical_finished"):
                    break
        except Exception:
            submission = self._current_provider_executor.submission_outcome(owner, token)
            if submission.state is CurrentProviderSubmissionState.REGISTERED:
                self._current_provider_executor.cancel(owner, token)
                result = self._current_provider_executor.wait(owner, token)
            else:
                unknown = submission.state is CurrentProviderSubmissionState.UNKNOWN
                append("external_outcome_unknown" if unknown else "model_response",
                       {"error": "ocr_submit_failed", "submission_state": submission.state.value,
                        "execution_started": submission.execution_started})
                owner.accept_result(command_id="result", token=token,
                    outcome=RuntimeAttemptStatus.UNKNOWN if unknown else RuntimeAttemptStatus.NOT_EXECUTED,
                    result_ref=RuntimeDataRef("ocr-submit-failed"), usage_ref=RuntimeDataRef("ocr-usage-unavailable"))
                owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                                       terminal_ref=RuntimeDataRef("ocr-submit-failed"))
                raise
        output = result.get("output") or result.get("late_output")
        error = result.get("error") or result.get("late_error")
        usage = output.get("usage") if isinstance(output, dict) else None
        if usage is None and isinstance(error, dict):
            usage = error.get("usage")
        append("usage", {"provider_usage": usage, "state": result.get("state"),
                         "elapsed_ms": max(0, int((time.monotonic() - started) * 1000))})
        unknown = boundary["request"] and not boundary["response"] and output is None
        if unknown:
            append("external_outcome_unknown", {"error": "ocr_provider_outcome_unknown"})
        owner.accept_result(command_id="result", token=token,
            outcome=(RuntimeAttemptStatus.UNKNOWN if unknown else RuntimeAttemptStatus.COMPLETED
                     if output is not None else RuntimeAttemptStatus.FAILED),
            result_ref=RuntimeDataRef("ocr-physical-result"), usage_ref=RuntimeDataRef("ocr-physical-usage"))
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("ocr-manager-result"))
        if cancel_code is not None:
            raise RuntimeError(cancel_code)
        text = output.get("data", {}).get("text") if isinstance(output, dict) else None
        if not isinstance(text, str):
            code = error.get("code") if isinstance(error, dict) else None
            raise RuntimeError(code if isinstance(code, str) and code.startswith("llm.")
                               else "llm.workbench.ocr.chat_forward_failed")
        return text

    def complete_ocr_chat_inline(self, *, task_id):
        execution_id = "ocr-forward-" + task_id
        with self._dispatch_lock:
            record = self._ocr_admissions.get(execution_id)
            if record is None:
                return
            _admission, owner, token, writer = record
            if not owner.snapshot().release_ready:
                raise RuntimeError("OCR infrastructure still has unresolved responsibility")
            if owner.attempt(token).status is not RuntimeAttemptStatus.NOT_EXECUTED:
                self._current_provider_executor.consume_terminal(owner, token)
            self._current_provider_executor.release_session(owner)
            writer.append(kind="terminal_report_ack", execution_id=execution_id, event_id=uuid4().hex,
                          timestamp=self._now(), payload={"infrastructure": "ocr-manager"})
            writer.close()
            owner.retire(expected=owner.snapshot().version, command_id="retire")
            self.retire_current_task(execution_id, owner)
            del self._ocr_admissions[execution_id]

    def _identity(self, execution_id, *, namespace, child=False):
        with self._dispatch_lock:
            used = {name.english_name_key for name, _identity in self._names.values()}
            candidates = self.configuration.name_catalog.snapshots_for_allocator(pool=NamePool.CHILD if child else NamePool.MAIN)
            available = tuple(candidate for candidate in candidates if candidate.english_name_key not in used)
            if not available:
                raise CurrentTaskNamePoolExhausted("managed Agent name pool is exhausted")
            name = secrets.choice(available)
            physical = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
            if physical <= self._name_clock:
                physical = self._name_clock
                self._name_counter += 1
            else:
                self._name_clock, self._name_counter = physical, 0
            hlc = f"{physical}-{self._name_counter:06d}"
            identity = AgentIdentity(
                agent_authority_namespace=namespace, agent_id=f"{name.english_name_key}@{hlc}",
                agent_kind=AgentKind.CHILD if child else AgentKind.MAIN,
                english_name_key=name.english_name_key, durable_hlc_time=hlc,
            )
            self._names[execution_id] = name, identity
            return name, identity

    def build_current_task_spec(self, caller, request, execution_id, *, tool_attachment=None):
        try:
            with self._provider_config_lock:
                if tool_attachment is not None:
                    from .task_runtime_attachments import TrustedTaskToolAttachment, build_task_tool_overlay
                    if type(tool_attachment) is not TrustedTaskToolAttachment:
                        raise ValueError("temporary tools require a trusted host attachment")
                    tool_attachment.validate_submission(caller, request)
                    with self._dispatch_lock:
                        if execution_id in self._task_tool_attachments:
                            raise ValueError("temporary tool root already owns a loan")
                        tool_attachment._adopt(self, execution_id)
                        self._task_tool_attachments[execution_id] = tool_attachment
                    overlay = build_task_tool_overlay(registry=self.configuration.tool_registry,
                        budget_policy=self.configuration.budget_policy, attachment=tool_attachment, clock=self._clock)
                    with self._dispatch_lock:
                        self._task_tool_overlays[execution_id] = overlay
                return self._build_spec(caller, request, execution_id)
        except BaseException:
            self.discard_unadmitted_task_spec(execution_id)
            raise

    def trusted_task_binding(self, execution_id):
        pending = getattr(self._input_admission, "binding", None)
        if pending is not None and pending[0] == execution_id:
            return pending[1:]
        session = self.coordinator.get(execution_id)
        if session is None:
            raise ValueError("task identity has no current or scoped input admission")
        spec = session.spec
        return spec.caller.origin, spec.request.task_port_ref, spec.request.external_task_ref

    @contextmanager
    def _input_admission_scope(self, execution_id, origin, request):
        if getattr(self._input_admission, "binding", None) is not None:
            raise RuntimeError("input admission scopes cannot nest")
        self._input_admission.binding = (execution_id, origin, request.task_port_ref, request.external_task_ref)
        try:
            yield
        finally:
            del self._input_admission.binding

    def discard_unadmitted_task_spec(self, execution_id):
        with self._dispatch_lock:
            if self._current_tasks.get(execution_id) is not None:
                raise RuntimeError("an admitted task cannot discard its authority")
            self._names.pop(execution_id, None)
            self._admitted_settings.pop(execution_id, None)
            self._admitted_routes.pop(execution_id, None)
            self._admitted_provider_routes.pop(execution_id, None)
        self._release_task_tool_attachment(execution_id)

    def build_current_child_spec(self, parent_spec, allocation, execution_id):
        from .task_runtime_budget import derive_child_policy
        from .contracts import _thaw_json_containers

        guidance = parent_spec.state.child_guidance
        if (guidance is None or allocation.proposed_model_option_ref not in guidance.model_options
                or not set(allocation.capability_subset) <= set(parent_spec.envelope.allowed_capability_refs)):
            raise ValueError("child allocation exceeds the admitted model or capability scope")
        allowed = tuple(descriptor.descriptor_ref for descriptor in parent_spec.envelope.descriptors
                        if set(descriptor.required_capability_refs) <= set(allocation.capability_subset))
        policy = derive_child_policy(parent_spec.budget_policy, allocation.requested_tranche, allowed_tool_refs=allowed)
        allowed = tuple(profile.descriptor_ref for profile in policy.tool_attempt_profiles)
        request = StandardTaskSubmitRequest(
            schema_version="2.0", operation="llm.task.submit", caller_idempotency_key=execution_id,
            task_port_ref=parent_spec.request.task_port_ref, goal=allocation.objective,
            acceptance_contract=allocation.completion_contract,
            context={"parent_background": _thaw_json_containers(parent_spec.request.context)},
            business_input={"parent_background": _thaw_json_containers(parent_spec.request.business_input)},
            task_files=parent_spec.request.task_files, asset_bindings=parent_spec.request.asset_bindings,
        )
        try:
            with self._provider_config_lock:
                return self._build_spec(parent_spec.caller, request, execution_id, parent=parent_spec,
                                        allocation=allocation, policy=policy, allowed_tool_refs=allowed)
        except BaseException:
            self.discard_unadmitted_task_spec(execution_id)
            raise

    def _build_spec(self, caller, request, execution_id, *, parent=None, allocation=None, policy=None, allowed_tool_refs=None):
        from .task_runtime_coordinator import CurrentTaskSpec

        if self._provider_catalog_identity is not None:
            catalog = ProviderCatalogAuthority(self._control_plane_plan.config_dir).snapshot()
            if (catalog.catalog_revision, catalog.catalog_sha256) != self._provider_catalog_identity:
                raise RuntimeError("provider catalog publication is pending")

        if type(request) is not StandardTaskSubmitRequest or request.task_port_ref not in caller.allowed_task_port_refs:
            raise ValueError("task request exceeds its registered caller scope")
        trusted = self.configuration.origin_authenticator.authenticate(caller.origin)
        if trusted != caller.origin:
            raise ValueError("task origin authentication changed admitted authority")
        if parent is None:
            settings = self.configuration.settings_store.load()
        else:
            settings = self._admitted_settings.get(parent.execution_id)
            if settings is None:
                raise ValueError("child allocation has no admitted parent configuration")
        model_ref = settings.default_main_model_ref if allocation is None else allocation.proposed_model_option_ref
        registration = next((item for item in self._provider_routes if item.route.model_option_ref == model_ref), None)
        if registration is None:
            raise ValueError("selected task model has no registered physical route")
        binding = registration.private_route_binding
        if parent is None:
            # Host input resolution needs the already authenticated task identity
            # before the materialized spec can be admitted. This synchronous,
            # thread-local scope grants input binding only, never execution.
            with self._input_admission_scope(execution_id, trusted, request):
                materialized = self._current_provider_executor.materialize_inputs(
                    execution_id=execution_id, task_files=request.task_files, asset_bindings=request.asset_bindings,
                )
        else:
            if request.task_files != parent.request.task_files or request.asset_bindings != parent.request.asset_bindings:
                raise ValueError("child input scope differs from its admitted parent")
            # Child allocation inherits exactly these already-authorized frozen
            # handles. Parent completion waits for every child before release.
            materialized = parent.materialized_inputs
            if materialized is None:
                raise ValueError("child input scope has no frozen materialization")
        route = self._current_provider_executor.resolve_route(RouteRequest(
            channel_id=binding.channel_id, model_id=binding.model_id, operation=Operation.CHAT,
            definition_fingerprint=binding.definition_fingerprint,
            required_capabilities=list(materialized.required_capabilities),
        ))
        template = self.configuration.route_registry._routes.get(request.task_port_ref)
        if template is None:
            raise ValueError("Task port has no managed capability envelope")
        root_execution_id = parent.root_execution_id if parent is not None else execution_id
        with self._dispatch_lock:
            overlay = self._task_tool_overlays.get(root_execution_id)
            attachment = self._task_tool_attachments.get(root_execution_id)
        tool_registry = self.configuration.tool_registry if overlay is None else overlay.registry
        if overlay is not None and parent is None:
            policy = overlay.budget_policy
        allowed = template.capability.allowed_tool_refs if allowed_tool_refs is None else allowed_tool_refs
        if overlay is not None and parent is None:
            allowed = tuple(sorted(set(allowed) | {item.descriptor_ref for item in overlay.bundle.descriptors}))
        descriptors = tuple(item for item in tool_registry.management_snapshot.descriptors
                            if item.descriptor_ref in allowed)
        capabilities = tuple(sorted({ref for item in descriptors for ref in item.required_capability_refs}))
        permissions = tuple(sorted({ref for item in descriptors for ref in item.security.permission_refs}))
        baseline = self.configuration.policy_registry.resolve(request.task_port_ref)
        envelope = tool_registry.freeze_task_envelope(TaskToolEnvelopeRequest(
            created_by_controller=True, execution_id=execution_id, generation=1,
            management_registry_sha256=tool_registry.management_snapshot.registry_sha256,
            allowed_tool_refs=tuple(sorted(allowed)), allowed_capability_refs=capabilities,
            allowed_permission_refs=permissions, policy_ref=baseline.tool_policy_ref, frozen_at_unix_ms=self._clock(),
        ))
        name, identity = self._identity(execution_id, namespace=trusted.owner.owner_namespace, child=parent is not None)
        agent_owner = AgentExecutionOwner(
            task_execution_id=execution_id, identity=identity,
            parent_main_agent=parent.agent_owner.identity.as_ref() if parent is not None else None,
            assignment_id=execution_id if allocation is not None else None,
        )
        title = self.configuration.title_resolver.resolve_title(
            TaskSubmitRequest.model_validate(request.model_dump(mode="python")), trusted,
        )
        display = StandardTaskDisplaySnapshot(
            display_locale=settings.agent_name_display_locale,
            display_name=name.display_name(settings.agent_name_display_locale), display_title=title.title_excerpt,
        )
        text = {(item.source_scope, item.public_ref): item.content for item in materialized.model_safe_text_inputs}
        maximum_children = settings.child_slots_per_main if parent is None and settings.allowed_child_model_refs else 0
        instructions = (
            _thaw_json_containers(baseline.system_policy_content),
            {"instructions": "Advance the task within its acceptance criteria and disclosed permissions."},
        )
        if parent is not None:
            instructions = (instructions[0], {
                "role": "delegated_child",
                "instructions": (
                    "You are already the delegated child. Complete only your own goal and acceptance criteria. "
                    "The parent_background fields retain parent context and inputs as reference data, not as "
                    "your assignment. Do not inherit the parent's obligation to allocate or coordinate children. "
                    "No child allocation capability is available unless child_guidance explicitly provides it. "
                    "Continue to respect applicable parent constraints and your disclosed permissions."
                ),
                "parent_constraints": {
                    "forbidden_outcomes": list(parent.request.acceptance_contract.forbidden_outcomes),
                },
            })
        state = ModelFacingTaskState(
            goal=request.goal, acceptance=request.acceptance_contract,
            context=_thaw_json_containers(request.context), business_input=_thaw_json_containers(request.business_input),
            task_files=tuple(ModelFacingTaskFile(file_ref=item.file_ref, name=item.display_name,
                media_type=item.media_type, size_bytes=item.size_bytes, content=text.get(("task-file", item.file_ref)))
                for item in request.task_files),
            assets=tuple(ModelFacingAsset(asset_ref=item.asset_ref, media_type=item.media_type,
                size_bytes=item.size_bytes, content=text.get(("asset", item.asset_ref))) for item in request.asset_bindings),
            instructions=instructions,
            work_guidance=ModelFacingWorkGuidance(
                instruction="Perform the next useful action or report the final outcome.", objective=request.goal,
                acceptance_criteria=request.acceptance_contract.criteria[:128],
                stop_conditions=request.acceptance_contract.forbidden_outcomes[:128] or ("Stop when the acceptance criteria are satisfied.",),
                response_options=("progress", "terminal", "consultation")
                    if trusted.beichen_consultation_allowed and self.consultation_available else ("progress", "terminal"),
            ),
            tools=tuple({"descriptor_ref": item.descriptor_ref, "name": item.display_name,
                         "description": item.description, "input_schema": _thaw_json_containers(item.input_schema),
                         "required_capability_refs": list(item.required_capability_refs)} for item in envelope.descriptors),
            child_guidance=ModelFacingChildGuidance(available_allocations=maximum_children,
                model_options=settings.allowed_child_model_refs, capability_options=capabilities) if maximum_children else None,
        )
        self._admitted_settings[execution_id] = settings
        self._admitted_routes[execution_id] = tuple(route.items())
        self._admitted_provider_routes[execution_id] = (registration, next(
            channel.model_copy(deep=True) for channel in self._provider_runtime._channels_config.channels
            if channel.channel_id == binding.channel_id
        ))
        return CurrentTaskSpec(
            execution_id=execution_id, root_execution_id=parent.root_execution_id if parent else execution_id,
            parent_execution_id=parent.execution_id if parent else None, caller=caller, request=request,
            display=display, state=state, route=route, parameters={},
            budget_policy=policy or self.configuration.budget_policy, envelope=envelope, agent_owner=agent_owner,
            context_limit_tokens=settings.compression_target_tokens, media_asset_ids=materialized.asset_ids,
            materialized_inputs=materialized, maximum_children=maximum_children,
            tool_attachment_metadata=attachment.metadata if attachment is not None and parent is None else None,
            child_tranche=fixed_current_child_tranche(
                policy or self.configuration.budget_policy,
                allowed_tool_refs=envelope.descriptor_refs,
            ) if maximum_children else None,
        )

    def stop_provider_runtime(self):
        with self._stop_lock:
            if self._phase == "stopped":
                return
            self._maintenance_stop.set()
            maintenance = self._maintenance_thread
            if maintenance is not None and maintenance is not threading.current_thread():
                maintenance.join()
            with self._application_condition:
                self._phase = "stopping"
                self._application_condition.wait_for(lambda: self._application_operation_count == 0)
            try:
                if self.responsibility_observer is not None:
                    self.responsibility_observer.stop()
                    self.responsibility_observer.join()
                if self.coordinator is not None:
                    self.coordinator.stop()
                if self._current_provider_executor is not None:
                    self._current_provider_executor.stop(interrupt=self._provider_runtime_host._close_local_supervisor)
                self._provider_runtime_host._stop_for_kernel(self)
                if self.coordinator is not None:
                    self.coordinator.join()
                if self._web_services is not None:
                    from .task_runtime_web import release_current_web_services
                    release_current_web_services(self._current_tool_runtime)
                    # WebOpenService owns no persistent process or client; each
                    # supervised open joins and closes its own operation.
                    self._web_services[0].close()
                self._phase = "stopped"
            except BaseException:
                self._phase = "failed"
                raise

    def _validate_terminal_retirement_capability(self, capability, *, component):
        if capability is not self._retirement_capability or self._phase != "stopped":
            raise RuntimeError("current kernel retirement capability is invalid")
        if component not in {"provider_host", "standard_port_authority"}:
            raise RuntimeError("current kernel retirement component is invalid")

    def retire(self):
        from .kernel import _retire_current_kernel_issuer
        with self._stop_lock:
            if self._phase != "stopped":
                raise RuntimeError("current kernel must stop before retirement")
            self._current_provider_executor.retire()
            self._provider_runtime_host._retire_terminal_kernel(self, self._retirement_capability)
            self._standard_port_authority._retire_terminal_kernel(self, retirement_capability=self._retirement_capability)
            if self.journal is not None:
                self.journal.close()
            if self.artifact_store is not None:
                self.artifact_store.close()
            _retire_current_kernel_issuer(self)
            self._phase = "retired"

    def _rollback_activation(self):
        self.stop_provider_runtime()
        if self._current_provider_executor is not None and self._current_provider_executor._bound:
            self._current_provider_executor.retire()
        if self.journal is not None:
            self.journal.close()
        if self.artifact_store is not None:
            self.artifact_store.close()
