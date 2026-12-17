"""Current-process production kernel and its static management configuration."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, replace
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
from .identity_contracts import AgentIdentity, AgentKind
from .managed_provider_wire import (
    ModelFacingAsset, ModelFacingChildGuidance, ModelFacingTaskFile,
    ModelFacingTaskState, ModelFacingWorkGuidance,
)
from .prompting import task_delegated_scope_instruction, task_tool_prompt_record
from .name_catalog import NamePool, available_name_snapshots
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
    shared_channel_config_root: Path | None = None
    shared_search_config: Path | None = None
    shared_channel_cache: object | None = None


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
        self._admitted_child_routes = {}
        self._admitted_furnace = {}
        self._owned_furnace = {}
        self._furnace = self._provider_runtime._furnace
        self._interactive_effect_bindings = {}
        self._interactive_runtime = None
        self.browser_sequence_transport = None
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
        if composition.shared_channel_cache is None:
            raise ValueError("current Task kernel requires the Beichen channel cache")
        self._provider_catalog_authority = composition.shared_channel_cache.providers
        self.credential_store = self._provider_catalog_authority.credential_store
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
        self.responsibility_observer = CurrentResponsibilityObserver(self._current_tool_runtime,
            provider=self._current_provider_executor if self._furnace is not None else None)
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
                       for member in self.coordinator.root_members(execution_id))):
            return False
        self._provider_runtime_host.release_managed_inputs(execution_id)
        self._release_furnace_snapshot(execution_id)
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
        with self._dispatch_lock:
            interactive = self._interactive_effect_bindings.get(execution_id)
            if interactive is not None:
                return interactive.spec.plugin_mcp_bundle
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
        interactive = self._interactive_effect_bindings.get(execution_id)
        if interactive is not None:
            return bool(interactive.owner is owner and interactive.spec.envelope is envelope
                        and interactive.spec.agent_owner is agent_owner)
        session = self.coordinator.get(execution_id)
        return bool(session is not None and self._current_tasks.get(execution_id) is owner
                    and session.spec.envelope is envelope and session.spec.agent_owner is agent_owner)

    def _authorize_interactive_web_body(self, runtime, owner):
        from .agent_runtime.contracts import InteractiveError
        from .task_runtime_web_body import WEB_BODY_AUTHORITY_ACTION
        from .tools.web import WEB_OPEN_DESCRIPTOR_REF

        if runtime is not self._current_tool_runtime or self._phase != "active":
            return False
        execution_id = owner.snapshot().version.execution_id
        turn = self._interactive_effect_bindings.get(execution_id)
        if turn is None or turn.owner is not owner or turn.shutdown_requested or turn.history_failed:
            return False
        try:
            allowed = self._interactive_runtime.authorized(turn.binding, WEB_BODY_AUTHORITY_ACTION,
                WEB_OPEN_DESCRIPTOR_REF, {"turn_id": turn.turn_id})
        except (OSError, InteractiveError):
            return False
        return (allowed is True and self._interactive_effect_bindings.get(execution_id) is turn
                and not turn.shutdown_requested and not turn.history_failed)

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
            interactive = self._interactive_effect_bindings.get(token.execution_id)
            if interactive is not None and not self._interactive_runtime.model_authorized(interactive):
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
            self._admitted_child_routes.pop(execution_id, None)
            self._admitted_furnace.pop(execution_id, None)
            self._interactive_effect_bindings.pop(execution_id, None)
            self._names.pop(execution_id, None)

    def release_interactive_inputs(self, turn):
        with self._dispatch_lock:
            if (self._interactive_effect_bindings.get(turn.execution_id) is not turn
                    or self._current_tasks.get(turn.execution_id) is not turn.owner
                    or not turn.owner.snapshot().release_ready):
                raise RuntimeError("interactive input release requires its settled owner")
        self._provider_runtime_host.release_managed_inputs(turn.execution_id)
        if turn.spec.materialized_execution_id is not None:
            self._provider_runtime_host.release_managed_inputs(turn.spec.materialized_execution_id)
        self._release_furnace_snapshot(turn.execution_id)

    def materialize_admitted_interactive(self, spec, attachments):
        if not attachments or self._furnace is None:
            return spec
        # Queue CAS replacement stages independently of the previous exact
        # admission so a failed write cannot overwrite an accepted copy.
        copy_id = "interactive-input-" + uuid4().hex
        try:
            materialized = self._current_provider_executor.materialize_interactive_copies(
                execution_id=copy_id, attachments=tuple(item for item in attachments if item.kind == "copy"))
            return replace(spec, materialized_inputs=materialized, materialized_execution_id=copy_id)
        except BaseException:
            self._provider_runtime_host.release_managed_inputs(copy_id)
            raise

    def discard_interactive_spec(self, spec):
        if spec.materialized_execution_id is not None:
            self._provider_runtime_host.release_managed_inputs(spec.materialized_execution_id)
        if (spec.parent_execution_id is None or spec.cli_harness) and spec.furnace_snapshot is not None:
            self._furnace.release(spec.furnace_snapshot)

    def _bind_furnace(self, *, kind, scope_id, routes, parent_id=None, review_proof=None, review_deadline_ns=None,
                      catalog_generation=None, tool_image_research=False):
        if self._furnace is None:
            return None
        from .furnace_client import FurnaceTransportError

        routes = tuple(routes)
        revisions = {registration.furnace_catalog_revision for registration, _ in routes}
        if len(revisions) != 1 or None in revisions:
            raise FurnaceTransportError("furnace.invalid_catalog")
        [(revision, generation)] = revisions
        if catalog_generation is not None and revision != catalog_generation:
            raise FurnaceTransportError("furnace.catalog_changed")
        return self._furnace.bind(kind=kind, scope_id=scope_id, parent_id=parent_id,
            catalog_generation=revision, furnace_generation=generation,
            routes=((values.private_route_binding.channel_id, values.private_route_binding.model_id, operation)
                    for values, operation in routes), review_proof=review_proof, review_deadline_ns=review_deadline_ns,
            **({"tool_image_research": True} if tool_image_research else {}))

    def _release_furnace_snapshot(self, execution_id):
        with self._dispatch_lock:
            snapshot = self._owned_furnace.pop(execution_id, None)
        if snapshot is not None:
            self._furnace.release(snapshot)

    def furnace_snapshot_for(self, request):
        return self._admitted_furnace.get(request.job_id)

    def furnace_effect_is_current(self, owner, token, request):
        if (self._phase != "active" or self._current_tasks.get(token.execution_id) is not owner
                or token.execution_id != request.job_id or token.attempt_id != request.step_id
                or (token.owner_epoch, token.execution_id, token.attempt_id) not in self._consumed_dispatches
                or not owner.snapshot().accepts_successor_work
                or owner.attempt(token).status is not RuntimeAttemptStatus.DISPATCHED):
            return False
        turn = self._interactive_effect_bindings.get(token.execution_id)
        return turn is None or (not turn.shutdown_requested and not turn.history_failed
            and self._interactive_runtime.model_authorized(turn))

    def _provider_credentials_current(self, request):
        if self._furnace is not None:
            # Definition edits are not a hard revoke. The bound owner checks
            # channel deletion and live authorization at the physical edge.
            return self.furnace_snapshot_for(request) is not None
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
        if channel.auth_kind != "bearer" or binding.credential_generation is None:
            return False
        try:
            secret = self.credential_store.resolve_for_provider(binding.credential_ref,
                expected_generation=binding.credential_generation).get_secret_value()
        except Exception:
            return False
        return hmac.compare_digest(secret.encode("utf-8"), channel.api_key.encode("utf-8"))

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

    def install_interactive_authority(self, validate_binding, *, sequence_transport=None, browser_transport=None):
        from .agent_runtime.runtime import InteractiveAgentRuntime
        if self._interactive_runtime is not None or not callable(validate_binding) or self._phase != "active":
            raise RuntimeError("interactive authority is not installable")
        self._interactive_runtime = InteractiveAgentRuntime(
            kernel=self, effects=self.coordinator.interactive_effects(), validate_binding=validate_binding,
            sequence_transport=sequence_transport,
        )
        self.browser_sequence_transport = browser_transport

    def dispatch_interactive(self, binding, operation, request):
        from core.shared.official_cli_wire import private_cli_option
        from .agent_runtime.contracts import ConversationRequest, InteractiveBinding, InteractiveError, MODEL_OPTIONS, TURN_OPERATIONS
        from .model_options import APPROVAL_REVIEW_ONLY

        runtime = self._interactive_runtime
        if runtime is None:
            raise InteractiveError("llm.interactive.authority_unavailable")
        request_type = ConversationRequest if operation == MODEL_OPTIONS else TURN_OPERATIONS.get(operation)
        if (type(binding) is not InteractiveBinding or binding.child is not None or type(request) is not request_type
                or request.project_id != binding.project_id or request.conversation_id != binding.conversation_id):
            raise InteractiveError("llm.interactive.scope_denied")
        if operation == MODEL_OPTIONS:
            from .agent_runtime.context import DEFAULT_INTERACTIVE_OUTPUT_TOKENS, context_limits

            with self._provider_config_lock:
                if runtime.authorized(binding, "model_options") is not True:
                    raise InteractiveError("llm.interactive.scope_denied")
                settings = self.configuration.settings_store.load()
                catalog = self.control_settings._model_options.public_projection(settings_revision=settings.revision)
                physical = {item.route.model_option_ref: item.private_route_binding for item in self._provider_routes}
                options = [item.model_dump(mode="json") for item in catalog.options if item.selectable
                    and "chat" in item.operations and item.model_option_ref in physical
                    and APPROVAL_REVIEW_ONLY not in item.capabilities
                    and item.model_option_ref in binding.model_refs
                    and runtime.authorized(binding, "model_options", item.model_option_ref) is True]
                if options:
                    max_output_tokens = (DEFAULT_INTERACTIVE_OUTPUT_TOKENS if binding.read_interactive_limits is None
                                         else binding.read_interactive_limits()[1])
                    channels = {channel.channel_id: channel for channel in self._provider_runtime._channels_config.channels}
                    for item in options:
                        route = physical[item["model_option_ref"]]
                        if (channel := channels.get(route.channel_id)) is not None and route.definition_fingerprint is not None:
                            limits = context_limits(channel=channel, max_output_tokens=max_output_tokens, route={
                                "channel_id": route.channel_id, "model_id": route.model_id,
                                "definition_fingerprint": route.definition_fingerprint,
                            })
                            item.update(limits.context_metadata())
            allowed = {item["model_option_ref"] for item in options}
            options.extend(private_cli_option(cli_id, label) for cli_id, label in self._interactive_cli_options(binding).items())
            return {"options": options, "settings_revision": catalog.settings_revision,
                "catalog_revision": catalog.catalog_revision, "default_model_option_ref": (
                    settings.default_main_model_ref if settings.default_main_model_ref in allowed else None)}
        action = operation.removeprefix("llm.interactive.")
        return runtime.dispatch(binding, action.removeprefix("turn."), request)

    def _interactive_cli_options(self, binding):
        from core.shared.official_cli_wire import CLI_MODEL_PREFIX, CLI_MODEL_REFS
        from .furnace_client import FurnaceTransportError

        if self._furnace is None or not any(ref in binding.model_refs for ref in CLI_MODEL_REFS):
            return {}
        try:
            options, _ = self._furnace.cli_options()
        except FurnaceTransportError:
            return {}  # A disconnected optional harness must not hide ordinary models.
        return {cli_id: label for cli_id, label in options.items()
                if (ref := CLI_MODEL_PREFIX + cli_id) in binding.model_refs
                and self._interactive_runtime.authorized(binding, "model_options", ref) is True}

    def _freeze_interactive_cli(self, binding, model_ref, cli_id, turn_id, *, sponsor_spec, root_spec):
        from core.shared.official_cli_wire import CLI_BRIDGE_SECONDS
        from .agent_runtime.codec import InteractiveCodec
        from .agent_runtime.contracts import InteractiveError
        from .agent_runtime.runtime import InteractiveTurnSpec
        from .contracts import BudgetVector
        from .furnace_client import FurnaceTransportError
        from .task_runtime_budget import RuntimeBudgetConflict, derive_child_policy

        if (model_ref not in binding.model_refs
                or self._interactive_runtime.authorized(binding, "model", model_ref) is not True):
            raise InteractiveError("llm.interactive.model_denied")
        if binding.child is not None and (sponsor_spec is None or root_spec is None or model_ref not in root_spec.child_model_refs):
            raise InteractiveError("llm.interactive.model_denied")
        if binding.open_sequence_skill is not None:
            raise InteractiveError("llm.interactive.cli_child_inputs_unsupported")
        if self._furnace is None:
            raise InteractiveError("llm.interactive.model_unavailable")
        execution_id = "interactive-" + turn_id
        registry = self.configuration.tool_registry
        policy = self.configuration.budget_policy
        child_tranche = None
        if root_spec is not None:
            # One harness dispatch, not the provider/tool/provider child cycle.
            # The extra ten seconds cover the bounded mailbox calls and cancellation proof.
            lease_ms = (CLI_BRIDGE_SECONDS + 10) * 1000
            child_tranche = BudgetVector(wall_time_ms=lease_ms, active_time_ms=lease_ms, child_lease_ms=lease_ms)
            try:
                policy = derive_child_policy(root_spec.budget_policy, child_tranche, allowed_tool_refs=())
            except RuntimeBudgetConflict:
                raise InteractiveError("llm.interactive.child_budget_unavailable") from None
        envelope = registry.freeze_task_envelope(TaskToolEnvelopeRequest(
            created_by_controller=True, execution_id=execution_id, generation=1,
            management_registry_sha256=registry.management_snapshot.registry_sha256,
            allowed_tool_refs=(), allowed_capability_refs=(), allowed_permission_refs=(),
            policy_ref="policy:workbench.interactive", frozen_at_unix_ms=self._clock(),
        ))
        try:
            options, generation = self._furnace.cli_options()
            if cli_id not in options:
                raise InteractiveError("llm.interactive.model_unavailable")
            snapshot = self._furnace.bind_cli(cli_id=cli_id, scope_id=execution_id + "-" + uuid4().hex,
                parent_id=binding.conversation_id, furnace_generation=generation)
        except FurnaceTransportError:
            raise InteractiveError("llm.interactive.model_unavailable") from None
        return InteractiveTurnSpec(execution_id, model_ref, {}, None, None, policy, envelope, None, 0,
            InteractiveCodec((), native=False, responses=False, structured=False),
            parent_execution_id=None if sponsor_spec is None else sponsor_spec.execution_id,
            child_slot_limit=0 if root_spec is None else root_spec.child_slot_limit, child_tranche=child_tranche,
            without_plugins=True, furnace_snapshot=snapshot, cli_harness=True)

    def execute_interactive_cli(self, spec, attempt_id, prompt, *, current):
        return self._furnace.run_cli(spec.furnace_snapshot, attempt_id, prompt, current=current)

    def freeze_interactive_turn(self, binding, model_ref, turn_id, *, sponsor_spec=None, root_spec=None,
                                without_plugins=False):
        from core.shared.official_cli_wire import CLI_MODEL_PREFIX, cli_model_id
        from core.shared.sequence_skill_wire import SKILL_READ_DESCRIPTOR_REF
        from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF, PLUGIN_SKILL_DESCRIPTOR_REF
        from .agent_runtime.browser_capture import is_conversation_browser_capture, supports_browser_capture
        from .agent_runtime.codec import InteractiveCodec
        from .agent_runtime.context import (DEFAULT_COMPACTION_RETAIN_PERCENT, DEFAULT_INTERACTIVE_OUTPUT_TOKENS,
                                            INTERACTIVE_CONTEXT_TARGET_TOKENS, context_limits)
        from .agent_runtime.contracts import InteractiveError
        from .agent_runtime.runtime import MAX_DISCLOSED_CHILD_MODELS, InteractiveTurnSpec, eligible_tool_descriptors
        from .model_options import ModelOptionError
        from .prompting import AgentRole
        from .plugins.lifecycle import split_material
        from .task_runtime_budget import derive_child_policy
        from .tools.web import WEB_OPEN_DESCRIPTOR_REF

        if (cli_id := cli_model_id(model_ref)) is not None:
            return self._freeze_interactive_cli(binding, model_ref, cli_id, turn_id,
                                                sponsor_spec=sponsor_spec, root_spec=root_spec)
        with self._provider_config_lock:
            if root_spec is None and self._provider_catalog_identity is not None:
                self._provider_catalog_authority.require_published(self._provider_catalog_identity)
            settings = self.configuration.settings_store.load()
            selectable = self._chat_provider_routes() if root_spec is None else dict(root_spec.child_provider_routes)
            if binding.child is None:
                ref = settings.default_main_model_ref if model_ref is None else model_ref
            else:
                if sponsor_spec is None or root_spec is None:
                    raise InteractiveError("llm.interactive.scope_denied")
                allowed = tuple(ref for ref in root_spec.child_model_refs if ref in binding.model_refs)
                if model_ref is not None and model_ref not in allowed:
                    raise InteractiveError("llm.interactive.model_denied")
                ref = model_ref if model_ref is not None else next((ref for ref in allowed if ref in selectable), None)
            if ref is None:
                raise InteractiveError("llm.interactive.model_unavailable")
            admitted_check = getattr(binding, "authorize_admitted_model", None)
            allowed = (self._interactive_runtime.authorized(binding, "model", ref) is True if root_spec is None
                       or admitted_check is None else admitted_check(ref) is True)
            if ref not in binding.model_refs or not allowed:
                raise InteractiveError("llm.interactive.model_denied")
            chosen = selectable.get(ref)
            if chosen is None:
                raise InteractiveError("llm.interactive.model_unavailable")
            registration, channel = chosen
            physical = registration.private_route_binding
            capabilities = next(model.capabilities for model in channel.models if model.model_id == physical.model_id)
            route = self._current_provider_executor.resolve_route(RouteRequest(channel_id=physical.channel_id,
                model_id=physical.model_id, operation=Operation.CHAT, definition_fingerprint=physical.definition_fingerprint),
                channel_snapshot=channel)
            parent_limits = None if root_spec is None else root_spec.context_limits
            read_retain_percent = binding.read_compaction_retain_percent
            if parent_limits is not None:
                retain_percent, max_output_tokens = parent_limits.compaction_retain_percent, parent_limits.configured_output_tokens
            elif binding.read_interactive_limits is not None:
                retain_percent, max_output_tokens = binding.read_interactive_limits()
            else:
                retain_percent = DEFAULT_COMPACTION_RETAIN_PERCENT if read_retain_percent is None else read_retain_percent()
                max_output_tokens = DEFAULT_INTERACTIVE_OUTPUT_TOKENS
            limits = context_limits(INTERACTIVE_CONTEXT_TARGET_TOKENS, channel=channel, route=route,
                                    compaction_retain_percent=retain_percent, max_output_tokens=max_output_tokens)
            execution_id = "interactive-" + turn_id
            registry = self.configuration.tool_registry
            catalog = registry.management_snapshot
            policy = self.configuration.budget_policy
            role = AgentRole.GENERAL if binding.child is None else AgentRole(binding.child.role)
            without_plugins = (without_plugins or (sponsor_spec is not None and sponsor_spec.without_plugins)
                               or (root_spec is not None and root_spec.without_plugins))
            capture_plugin = getattr(binding, "capture_plugin_material", None)
            if without_plugins or (root_spec is not None and root_spec.material_owner is None and self._furnace is not None):
                material = (None, ())
            elif self._furnace is not None and capture_plugin is not None:
                material = capture_plugin(role.value, turn_id, None if root_spec is None else root_spec.material_owner)
            else:
                material = (None, ()) if binding.read_plugin_material is None else binding.read_plugin_material(role.value)
            plugin_material, plugin_snapshot = split_material(material)
            descriptors = tuple(item for item in eligible_tool_descriptors(catalog, policy)
                if item.descriptor_ref in binding.tool_refs and (not is_conversation_browser_capture(item.descriptor_ref)
                    or supports_browser_capture(channel, physical.model_id, furnace=self._furnace is not None))
                and (item.descriptor_ref != PLUGIN_SKILL_DESCRIPTOR_REF or plugin_material[1]))
            web_body = self._current_tool_runtime._web_body_tool
            if (web_body is not None and WEB_OPEN_DESCRIPTOR_REF in {item.descriptor_ref for item in descriptors}
                    and (sponsor_spec is None or {WEB_OPEN_DESCRIPTOR_REF, web_body.descriptors[0].descriptor_ref}
                         <= set(sponsor_spec.envelope.descriptor_refs))):
                from .task_runtime_attachments import _build_private_tool_overlay

                overlay = _build_private_tool_overlay(registry=registry, budget_policy=policy, private=web_body, clock=self._clock)
                registry, policy = overlay.registry, overlay.budget_policy
                catalog = registry.management_snapshot
                descriptors = (*descriptors, *web_body.descriptors)
            # Plugin MCP is available only to this root's frozen tool envelope,
            # not to ordinary Task ports or automatically to children.
            native = "tool_calling" in capabilities and channel.adapter not in {"ollama", "llama_cpp"}
            plugin_mcp = (binding.read_plugin_mcp() if not without_plugins and native and binding.child is None
                          and binding.read_plugin_mcp is not None else None)
            if plugin_mcp is not None:
                from .task_runtime_attachments import _build_private_tool_overlay

                overlay = _build_private_tool_overlay(registry=registry, budget_policy=policy, private=plugin_mcp, clock=self._clock)
                registry, policy = overlay.registry, overlay.budget_policy
                catalog = registry.management_snapshot
                descriptors = (*descriptors, *plugin_mcp.descriptors)
            child_tranche = None
            if binding.child is not None:
                # Sponsoring an agent does not add new capabilities to the
                # live caller's admitted tool envelope or mint another budget.
                permitted = set(sponsor_spec.envelope.descriptor_refs)
                child_tranche = fixed_current_child_tranche(root_spec.budget_policy,
                    allowed_tool_refs=tuple(item.descriptor_ref for item in descriptors if item.descriptor_ref in permitted))
                policy = derive_child_policy(root_spec.budget_policy, child_tranche,
                    allowed_tool_refs=tuple(sorted(permitted)))
                descriptors = tuple(item for item in descriptors if policy.tool_attempt_profile(item.descriptor_ref) is not None)
            envelope = registry.freeze_task_envelope(TaskToolEnvelopeRequest(
                created_by_controller=True, execution_id=execution_id, generation=1,
                management_registry_sha256=catalog.registry_sha256,
                allowed_tool_refs=tuple(sorted(item.descriptor_ref for item in descriptors)),
                allowed_capability_refs=tuple(sorted({ref for item in descriptors for ref in item.required_capability_refs})),
                allowed_permission_refs=tuple(sorted({ref for item in descriptors for ref in item.security.permission_refs})),
                policy_ref="policy:workbench.interactive", frozen_at_unix_ms=self._clock(),
            ))
            # Keep the subordinate material reader inside the normal sponsor
            # envelope, but do not disclose it to a root or an unbound child.
            model_descriptors = tuple(item for item in descriptors if item.descriptor_ref != SKILL_READ_DESCRIPTOR_REF
                                      or binding.open_sequence_skill is not None)
            children = ({ref: selectable[ref] for ref in settings.allowed_child_model_refs
                         if ref in selectable and ref in binding.model_refs} if root_spec is None else dict(root_spec.child_provider_routes))
            child_slots = settings.child_slots_per_main if root_spec is None else root_spec.child_slot_limit
            child_refs = tuple(children) if root_spec is None else root_spec.child_model_refs
            child_cli_options = ()
            if (root_spec is None and child_slots > 0
                    and any(item.descriptor_ref == AGENT_DESCRIPTOR_REF for item in model_descriptors)):
                child_cli_options = tuple((CLI_MODEL_PREFIX + cli_id, label)
                                          for cli_id, label in self._interactive_cli_options(binding).items())
                child_refs += tuple(ref for ref, _ in child_cli_options)
            read_notes = binding.read_child_model_notes
            child_notes = ()
            if (read_notes is not None and binding.child is None and child_slots > 0 and children
                    and any(item.descriptor_ref == AGENT_DESCRIPTOR_REF for item in model_descriptors)):
                disclosed = tuple(sorted(children)[:MAX_DISCLOSED_CHILD_MODELS])
                notes_by_ref = dict(read_notes(disclosed))
                labels = {item.model_option_ref: item.display_name
                          for item in self.control_settings._model_options.options
                          if item.model_option_ref in notes_by_ref}
                child_notes = tuple((ref, labels[ref], notes_by_ref[ref])
                                    for ref in disclosed if ref in labels)
            try:
                snapshot = (root_spec.furnace_snapshot if root_spec is not None else self._bind_furnace(
                    kind="interactive", scope_id=execution_id + "-" + uuid4().hex, parent_id=binding.conversation_id,
                    routes=((row, Operation.CHAT) for row in (registration, *(item[0] for item in children.values())))))
            except RuntimeError:
                raise InteractiveError("llm.interactive.model_unavailable") from None
            return InteractiveTurnSpec(execution_id, ref, route, registration, channel, policy, envelope, None,
                limits.input_limit_tokens, InteractiveCodec(model_descriptors, native=native,
                    responses=channel.options.get("api_variant") == "responses",
                    structured="structured_output" in capabilities, delegated=binding.child is not None,
                    role=role, plugin_material=plugin_material),
                parent_execution_id=None if sponsor_spec is None else sponsor_spec.execution_id,
                child_slot_limit=child_slots,
                child_model_refs=child_refs,
                child_tranche=child_tranche, plugin_mcp_bundle=plugin_mcp, context_limits=limits,
                without_plugins=without_plugins, plugin_snapshot=plugin_snapshot,
                furnace_snapshot=snapshot, child_provider_routes=tuple(children.items()),
                material_owner=getattr(material, "loan", None),
                budget_root_identity=None if root_spec is None else root_spec.agent_owner.identity.as_ref(),
                child_model_notes=child_notes, child_cli_options=child_cli_options)

    def admit_interactive_effects(self, turn):
        from .task_runtime_budget import RuntimeBudgetState
        from .task_runtime_state import RuntimeTaskUpdate
        spec = turn.spec
        if spec.envelope.descriptor_refs:
            _, identity = self._identity(turn.execution_id, namespace="workbench/interactive", child=turn.binding.child is not None)
            spec = replace(spec, agent_owner=AgentExecutionOwner(task_execution_id=turn.execution_id, identity=identity,
                parent_main_agent=spec.budget_root_identity,
                assignment_id=None if turn.binding.child is None else turn.execution_id))
            turn.spec = spec
        try:
            owner = self._current_tasks.admit(execution_id=turn.execution_id, command_id="admit:" + turn.execution_id,
                                             admission=RuntimeValueRef("interactive-admission", spec))
        except BaseException:
            self.discard_unadmitted_task_spec(turn.execution_id)
            raise
        turn.owner = owner
        owner.publish(expected=owner.snapshot().version, command_id="initialize", update=RuntimeTaskUpdate(
            budget=RuntimeValueRef("budget-0", RuntimeBudgetState.initial(spec.budget_policy))))
        with self._dispatch_lock:
            if not spec.cli_harness:
                self._admitted_routes[turn.execution_id] = tuple(spec.route.items())
                self._admitted_provider_routes[turn.execution_id] = spec.provider_registration, spec.channel
            self._interactive_effect_bindings[turn.execution_id] = turn
            if spec.furnace_snapshot is not None:
                self._admitted_furnace[turn.execution_id] = spec.furnace_snapshot
                if turn.binding.child is None or spec.cli_harness:
                    self._owned_furnace[turn.execution_id] = spec.furnace_snapshot
        if spec.agent_owner is not None:
            self._current_tool_runtime.bind_task(owner=owner, envelope=spec.envelope, agent_owner=spec.agent_owner,
                                                 interactive=True)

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
        snapshot = None
        if self._furnace is not None:
            with self._provider_config_lock:
                channel = next(item for item in self._provider_runtime._channels_config.channels
                               if item.channel_id == binding.channel_id)
                model = next(item for item in channel.models if item.model_id == binding.model_id)
                operation = (Operation.IMAGE_UNDERSTANDING if Operation.IMAGE_UNDERSTANDING in model.operations else Operation.CHAT)
                request = request.model_copy(update={"operation": operation})
                snapshot = self._bind_furnace(kind="task", scope_id=request.job_id, routes=((registration, operation),))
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
            if snapshot is not None:
                self._admitted_furnace[request.job_id] = self._owned_furnace[request.job_id] = snapshot
                self._admitted_provider_routes[request.job_id] = registration, channel
        boundary = {"request": False, "response": False}

        def append(kind, payload):
            writer.append(kind=kind, execution_id=request.job_id, event_id=uuid4().hex,
                          timestamp=self._now(), payload=payload, attempt_id=token.attempt_id)

        def observe(kind, payload):
            append(kind, payload)
            if kind == "model_request":
                boundary["request"] = True
            elif payload.get("status_code") is not None or payload.get("physical_outcome") == "succeeded":
                boundary["response"] = True

        def check_current():
            if cancellation.is_set():
                from ..providers import ProviderExecutionError
                raise ProviderExecutionError("llm.request_cancelled", "The original OCR request was cancelled.")

        observe.furnace_check = check_current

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
                if result.get("physical_finished") or result.get("outcome_unknown"):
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
        unknown = result.get("outcome_unknown") or (boundary["request"] and not boundary["response"] and output is None)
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
        self._release_furnace_snapshot(execution_id)

    def _identity(self, execution_id, *, namespace, child=False):
        with self._dispatch_lock:
            candidates = self.configuration.name_catalog.snapshots_for_allocator(pool=NamePool.CHILD if child else NamePool.MAIN)
            available = available_name_snapshots(candidates, (name for name, _identity in self._names.values()))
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

    def build_current_task_spec(self, caller, request, execution_id, *, tool_attachment=None, plugin_plan=None,
                                beichen_skill_access=None):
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
                return self._build_spec(caller, request, execution_id, plugin_plan=plugin_plan,
                                        beichen_skill_access=beichen_skill_access)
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

    def current_task_sequence_alerts(self, session) -> str:
        if session.spec.parent_execution_id is not None:
            return ""
        with self._dispatch_lock:
            attachment = self._task_tool_attachments.get(session.execution_id)
        if (attachment is None or attachment.monitor_alerts is None or session.spec.caller != attachment.caller
                or not set(session.spec.envelope.descriptor_refs).intersection(
                    item.descriptor_ref for item in attachment.bundle.descriptors)):
            return ""
        return attachment.monitor_alerts(session.execution_id)

    def _current_task_image_loan(self, session):
        if self.coordinator.get(session.execution_id) is not session:
            return None
        with self._dispatch_lock:
            attachment = self._task_tool_attachments.get(session.spec.root_execution_id)
        if (attachment is None or attachment.take_image is None or session.spec.caller != attachment.caller
                or not session.owner.snapshot().accepts_successor_work):
            return None
        return attachment

    def take_current_tool_image(self, session, attempt_ref):
        attachment = self._current_task_image_loan(session)
        return attachment.take_image(session.execution_id, attempt_ref) if attachment is not None else None

    def record_current_tool_image_receipt(self, session, receipt):
        attachment = self._current_task_image_loan(session)
        if attachment is None or receipt["execution_id"] != session.execution_id:
            raise ValueError("tool image receipt no longer belongs to an active task loan")
        attachment.record_image_receipt(receipt)

    def task_tool_image_uses_furnace(self, session):
        snapshot = self._admitted_furnace.get(session.execution_id)
        return snapshot is not None and getattr(snapshot, "tool_image_research", False)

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
            self._admitted_child_routes.pop(execution_id, None)
            self._admitted_furnace.pop(execution_id, None)
        self._release_furnace_snapshot(execution_id)
        self._release_task_tool_attachment(execution_id)

    def build_current_child_spec(self, parent_spec, allocation, execution_id, *, sequence_skill_offer=None):
        from core.shared.sequence_skill_wire import SKILL_READ_DESCRIPTOR_REF
        from .task_runtime_budget import derive_child_policy
        from .contracts import _thaw_json_containers

        guidance = parent_spec.state.child_guidance
        if (guidance is None or allocation.proposed_model_option_ref not in guidance.model_options
                or not set(allocation.capability_subset) <= set(parent_spec.envelope.allowed_capability_refs)):
            raise ValueError("child allocation exceeds the admitted model or capability scope")
        allowed = tuple(descriptor.descriptor_ref for descriptor in parent_spec.envelope.descriptors
                        if set(descriptor.required_capability_refs) <= set(allocation.capability_subset)
                        and (descriptor.descriptor_ref != SKILL_READ_DESCRIPTOR_REF or sequence_skill_offer is not None))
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
                                        allocation=allocation, policy=policy, allowed_tool_refs=allowed,
                                        sequence_skill_offer=sequence_skill_offer)
        except BaseException:
            self.discard_unadmitted_task_spec(execution_id)
            raise

    def _build_spec(self, caller, request, execution_id, *, parent=None, allocation=None, policy=None,
                    allowed_tool_refs=None, plugin_plan=None, sequence_skill_offer=None, beichen_skill_access=None):
        from core.shared.sequence_skill_wire import SKILL_READ_DESCRIPTOR_REF
        from .task_runtime_coordinator import CurrentTaskSpec

        if parent is None and self._provider_catalog_identity is not None:
            self._provider_catalog_authority.require_published(self._provider_catalog_identity)

        if type(request) is not StandardTaskSubmitRequest or request.task_port_ref not in caller.allowed_task_port_refs:
            raise ValueError("task request exceeds its registered caller scope")
        trusted = self.configuration.origin_authenticator.authenticate(caller.origin)
        if trusted != caller.origin:
            raise ValueError("task origin authentication changed admitted authority")
        if parent is not None:
            plugin_plan = parent.plugin_plan
        if parent is None:
            settings = self.configuration.settings_store.load()
        else:
            settings = self._admitted_settings.get(parent.execution_id)
            if settings is None:
                raise ValueError("child allocation has no admitted parent configuration")
        current_routes = self._chat_provider_routes() if parent is None else self._admitted_child_routes.get(parent.execution_id, {})
        selectable_child_refs = set(current_routes)
        child_refs = tuple(ref for ref in settings.allowed_child_model_refs if ref in selectable_child_refs)
        maximum_children = settings.child_slots_per_main if parent is None and child_refs else 0
        model_ref = settings.default_main_model_ref if allocation is None else allocation.proposed_model_option_ref
        chosen = current_routes.get(model_ref)
        if chosen is None:
            raise ValueError("selected task model has no registered physical route")
        registration, channel = chosen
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
        ), channel_snapshot=channel)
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
        skill_profile = (policy or self.configuration.budget_policy).tool_attempt_profile(SKILL_READ_DESCRIPTOR_REF)
        installed_skill = (parent.installed_sequence_skill if parent is not None else
                           None if attachment is None else attachment.sequence_skill)
        if beichen_skill_access is not None and maximum_children and skill_profile is not None:
            if any(row.descriptor_ref == SKILL_READ_DESCRIPTOR_REF for row in tool_registry.management_snapshot.descriptors):
                installed_skill = beichen_skill_access.for_root(self.coordinator, execution_id)
        if parent is None and installed_skill is not None and skill_profile is not None:
            allowed = tuple(sorted(set(allowed) | {SKILL_READ_DESCRIPTOR_REF}))
        elif installed_skill is None:
            allowed = tuple(ref for ref in allowed if ref != SKILL_READ_DESCRIPTOR_REF)
        if sequence_skill_offer is not None and (parent is None or installed_skill is None):
            raise ValueError("Child Skill selection does not belong to the original Task")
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
        instructions = (
            _thaw_json_containers(baseline.system_policy_content),
            {"instructions": "Advance the task within its acceptance criteria and disclosed permissions."},
        )
        if parent is not None:
            instructions = (instructions[0], {
                "role": "delegated_child",
                "instructions": task_delegated_scope_instruction(),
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
            tools=tuple(task_tool_prompt_record(item) for item in envelope.descriptors
                        if item.descriptor_ref != SKILL_READ_DESCRIPTOR_REF or sequence_skill_offer is not None),
            child_guidance=ModelFacingChildGuidance(available_allocations=maximum_children,
                model_options=child_refs, capability_options=capabilities) if maximum_children else None,
        )
        child_routes = {ref: current_routes[ref] for ref in child_refs if ref in current_routes} if parent is None else {}
        native_tool_images_allowed = attachment is not None and attachment.take_image is not None
        if parent is None:
            snapshot = self._bind_furnace(kind="task", scope_id=execution_id,
                routes=((row, Operation.CHAT) for row in (registration, *(item[0] for item in child_routes.values()))),
                **({"tool_image_research": True} if native_tool_images_allowed else {}))
            if snapshot is not None:
                self._owned_furnace[execution_id] = snapshot
        else:
            snapshot = self._admitted_furnace.get(parent.execution_id)
        self._admitted_furnace[execution_id] = snapshot
        self._admitted_child_routes[execution_id] = child_routes
        self._admitted_settings[execution_id] = settings
        self._admitted_routes[execution_id] = tuple(route.items())
        self._admitted_provider_routes[execution_id] = registration, channel
        return CurrentTaskSpec(
            execution_id=execution_id, root_execution_id=parent.root_execution_id if parent else execution_id,
            parent_execution_id=parent.execution_id if parent else None, caller=caller, request=request,
            display=display, state=state, route=route, parameters={},
            budget_policy=policy or self.configuration.budget_policy, envelope=envelope, agent_owner=agent_owner,
            context_limit_tokens=settings.compression_target_tokens, media_asset_ids=materialized.asset_ids,
            materialized_inputs=materialized, maximum_children=maximum_children,
            tool_attachment_metadata=attachment.metadata if attachment is not None and parent is None else None,
            plugin_plan=plugin_plan,
            installed_sequence_skill=installed_skill if parent is None else None,
            native_tool_images_allowed=native_tool_images_allowed,
            child_tranche=fixed_current_child_tranche(
                policy or self.configuration.budget_policy,
                allowed_tool_refs=envelope.descriptor_refs,
            ) if maximum_children else None,
        )

    def _chat_provider_routes(self):
        channels = {channel.channel_id: channel for channel in self._provider_runtime._channels_config.channels}
        choices = {}
        for registration in self._provider_routes:
            value = registration.private_route_binding
            channel = channels.get(value.channel_id)
            if (value.reviewer_only or channel is None or not channel.enabled or not channel.credential_ready
                    or not any(model.model_id == value.model_id and Operation.CHAT in model.operations for model in channel.models)):
                continue
            choices[registration.route.model_option_ref] = registration, channel.model_copy(deep=True)
        return choices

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
                if self._interactive_runtime is not None:
                    self._interactive_runtime.stop()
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
