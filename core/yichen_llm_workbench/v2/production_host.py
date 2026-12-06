from __future__ import annotations

from contextlib import nullcontext

import threading
from dataclasses import replace
from collections.abc import Mapping
from enum import StrEnum
from pathlib import Path
from types import MappingProxyType

from ..bootstrap_roots import WorkbenchRoots
from ..contracts import Operation
from ..ocr import WorkbenchOcrError, WorkbenchOcrRegistry
from .admission import TrustedOriginAuthenticator
from .approval_review import ApprovalReviewLane, ApprovalReviewUnavailable, require_approval_model
from .config import ROLE_OPERATIONS
from .control_settings import ControlSettingsError
from .kernel import (
    KernelControlPlanePlan,
    WorkbenchV2ApplicationPort,
    WorkbenchV2ControlPort,
    WorkbenchV2TaskPort,
    create_workbench_v2_production_kernel,
)
from .production_config import (
    ManagedNonWebToolBundle,
    ProductionConfigError,
    WorkbenchV2ProductionAssembly,
    assemble_workbench_v2_production_config,
    validate_workbench_v2_production_settings,
    prepare_provider_catalog_publication,
)
from .management_catalog import (
    ManagedCatalogAuthority,
    ManagedCatalogError,
    ManagedCatalogSnapshot,
)
from .model_options import ModelOptionError
from .provider_media import ProviderInputResolver
from .standard_port_authority import (
    StandardControlPortEvidence,
    StandardPortAuthorityRegistry,
    StandardTaskPortEvidence,
)
from .standard_port_contracts import (
    StandardControlCallerGrant,
    StandardTaskCallerGrant,
    StandardTaskResponse,
)
from .runtime_instances import begin_clean_runtime_instance
from .tools.registry import ManagementToolRegistrySnapshot
from .store.store import _DetachedWriterFileLock, _WriterFileLock


class ProductionHostError(RuntimeError):
    pass


class ProductionHostStartupError(ProductionHostError):
    pass


class ProductionHostPhase(StrEnum):
    PREPARED = "prepared"
    STARTING = "starting"
    RUNNING = "running"
    STOPPING = "stopping"
    STOPPED = "stopped"
    RETIRING = "retiring"
    RETIRED = "retired"
    FAILED = "failed"


_PRODUCTION_ROOT_AUTHORITY_FILENAME = "production-root-authority.lock"


class _WorkbenchV2ProductionRootAuthority:
    """Strict physical owner of one production data root across host epochs."""

    __slots__ = ("_data_root", "_lock")

    def __init__(
        self,
        *,
        data_root: Path,
        lock: _DetachedWriterFileLock,
    ) -> None:
        self._data_root = data_root
        self._lock: _DetachedWriterFileLock | None = lock

    @classmethod
    def acquire(cls, data_root: Path) -> "_WorkbenchV2ProductionRootAuthority":
        root = Path(data_root).resolve()
        path = root / "v2_control" / _PRODUCTION_ROOT_AUTHORITY_FILENAME
        writer = _WriterFileLock(path, blocking=False)
        entered = False
        try:
            writer.__enter__()
            entered = True
            detached = writer._detach_for_live_epoch()
            entered = False
            detached.verify_live_epoch_hold()
        except Exception as error:
            if entered:
                try:
                    writer.__exit__(None, None, None)
                except Exception as cleanup:
                    error.add_note(
                        "production root authority cleanup failed: "
                        + type(cleanup).__name__
                    )
            raise ProductionHostError(
                "production data root is already owned or unavailable"
            ) from error
        return cls(data_root=root, lock=detached)

    @property
    def is_held(self) -> bool:
        lock = self._lock
        return lock is not None and lock.is_held

    def require(self, data_root: Path) -> None:
        if Path(data_root).resolve() != self._data_root:
            raise ProductionHostError(
                "production root authority belongs to another data root"
            )
        lock = self._lock
        if lock is None or not lock.is_held:
            raise ProductionHostError("production root authority is unavailable")
        try:
            lock.verify_live_epoch_hold()
        except Exception as error:
            raise ProductionHostError(
                "production root authority identity changed"
            ) from error

    def close(self) -> None:
        lock = self._lock
        if lock is None:
            return
        self._lock = None
        lock.close()


class WorkbenchV2PublishedPorts:
    """The only production-host publication surface: standard Task and Control."""

    __slots__ = ("_control", "_startup_state", "_task")

    def __init__(
        self,
        *,
        task: Mapping[str, WorkbenchV2TaskPort],
        control: Mapping[str, WorkbenchV2ControlPort],
        startup_state: str,
    ) -> None:
        if (
            not task
            or not control
            or any(type(port) is not WorkbenchV2TaskPort for port in task.values())
            or any(type(port) is not WorkbenchV2ControlPort for port in control.values())
            or startup_state != "handoff_complete"
        ):
            raise ProductionHostStartupError(
                "standard ports cannot be published before startup handoff"
            )
        self._task = MappingProxyType(dict(task))
        self._control = MappingProxyType(dict(control))
        self._startup_state = startup_state

    @property
    def startup_state(self) -> str:
        return self._startup_state

    @property
    def task_names(self) -> tuple[str, ...]:
        return tuple(self._task)

    @property
    def control_names(self) -> tuple[str, ...]:
        return tuple(self._control)

    def task_port(self, name: str) -> WorkbenchV2TaskPort:
        try:
            return self._task[name]
        except KeyError as error:
            raise ProductionHostError("standard Task port name is not registered") from error

    def control_port(self, name: str) -> WorkbenchV2ControlPort:
        try:
            return self._control[name]
        except KeyError as error:
            raise ProductionHostError(
                "standard Control port name is not registered"
            ) from error

    def __copy__(self):
        raise TypeError("published standard ports cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("published standard ports cannot be copied")

    def __reduce__(self):
        raise TypeError("published standard ports cannot be serialized")


class WorkbenchV2ProductionHost:
    """One-way owner of one assembled unique kernel and its narrow ports."""

    __slots__ = (
        "_application",
        "_approval_reviews",
        "_assembly",
        "_lock",
        "_owns_root_authority",
        "_phase",
        "_published",
        "_root_authority",
    )

    def __init__(
        self,
        assembly: WorkbenchV2ProductionAssembly,
        *,
        _root_authority: _WorkbenchV2ProductionRootAuthority | None = None,
        _owns_root_authority: bool | None = None,
    ) -> None:
        if type(assembly) is not WorkbenchV2ProductionAssembly:
            raise ProductionHostError("production host assembly is invalid")
        data_root = assembly.control_plane_plan.config_dir.parent
        if _root_authority is None:
            if _owns_root_authority is not None:
                raise ProductionHostError(
                    "production root authority ownership is inconsistent"
                )
            root_authority = _WorkbenchV2ProductionRootAuthority.acquire(data_root)
            owns_root_authority = True
        else:
            if (
                type(_root_authority) is not _WorkbenchV2ProductionRootAuthority
                or type(_owns_root_authority) is not bool
            ):
                raise ProductionHostError(
                    "production root authority evidence is invalid"
                )
            _root_authority.require(data_root)
            root_authority = _root_authority
            owns_root_authority = _owns_root_authority
        self._assembly = assembly
        self._application: WorkbenchV2ApplicationPort | None = None
        self._approval_reviews = ApprovalReviewLane()
        self._published: WorkbenchV2PublishedPorts | None = None
        self._phase = ProductionHostPhase.PREPARED
        self._lock = threading.RLock()
        self._root_authority: _WorkbenchV2ProductionRootAuthority | None = (
            root_authority
        )
        self._owns_root_authority = owns_root_authority

    @property
    def _data_root(self) -> Path:
        return self._assembly.control_plane_plan.config_dir.parent

    def _require_root_authority(self) -> None:
        authority = self._root_authority
        if authority is None:
            raise ProductionHostError("production root authority is unavailable")
        authority.require(self._data_root)

    def _release_owned_root_authority(self) -> None:
        if not self._owns_root_authority:
            return
        authority = self._root_authority
        if authority is None:
            return
        authority.close()
        self._root_authority = None

    def _runtime_terminal_zero_active(self) -> bool:
        if self._phase is ProductionHostPhase.RETIRED:
            return True
        if self._phase is not ProductionHostPhase.FAILED:
            return False
        try:
            return bool(
                self._published is None
                and self._application is None
                and self._assembly.ocr_runtime_owner.closed
                and self._provider_is_retired_unowned(
                    self._assembly.provider_runtime_host
                )
            )
        except Exception:
            return False

    @property
    def phase(self) -> ProductionHostPhase:
        with self._lock:
            return self._phase

    @property
    def published_ports(self) -> WorkbenchV2PublishedPorts:
        with self._lock:
            if (
                self._phase is not ProductionHostPhase.RUNNING
                or self._published is None
            ):
                raise ProductionHostError("production standard ports are not published")
            return self._published

    def runtime_publication_identity(self) -> tuple[int, str, str]:
        """Return exact desired-catalog and sealed runtime-registry identity."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise ProductionHostError("production runtime identity is not published")
            catalog = self._assembly.managed_catalog_snapshot
            runtime = self._assembly.composition.tool_registry.management_snapshot
            return (
                catalog.catalog_revision,
                catalog.catalog_sha256,
                runtime.registry_sha256,
            )

    def runtime_tool_catalog_snapshot(self) -> ManagementToolRegistrySnapshot:
        """Return the exact sealed descriptor catalog published by this host."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise ProductionHostError("production runtime catalog is not published")
            return self._assembly.composition.tool_registry.management_snapshot

    def runtime_provider_catalog_identity(self) -> tuple[int, str]:
        """Return the provider catalog published for new agent admissions."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise ProductionHostError(
                    "production provider catalog identity is not published"
                )
            catalog = self._assembly.provider_catalog_snapshot
            return catalog.catalog_revision, catalog.catalog_sha256

    def interactive_model_refs(self) -> tuple[str, ...]:
        # Called by authorization at physical effect boundaries, including
        # while another thread is retiring this host. Read one published value.
        if self._phase is not ProductionHostPhase.RUNNING:
            return ()
        assembly = self._assembly
        routes = {item.route.model_option_ref for item in assembly.provider_routes}
        return tuple(item.model_option_ref for item in assembly.control_plane_plan.model_options.options
                     if item.selectable and "chat" in item.operations and item.model_option_ref in routes
                     and not item.private_route_binding.reviewer_only)

    def interactive_permission_model_options(self) -> list[dict]:
        if self._phase is not ProductionHostPhase.RUNNING:
            return []
        assembly = self._assembly
        routes = {item.route.model_option_ref for item in assembly.provider_routes}
        return [{"ref": item.model_option_ref, "display_name": item.display_name,
                 "channel_id": item.private_route_binding.channel_id}
                for item in assembly.control_plane_plan.model_options.options
                if item.selectable and item.model_option_ref in routes
                and not item.private_route_binding.reviewer_only
                and any(op in item.operations for op in ("chat", "speech_to_text", "text_to_speech"))]

    def interactive_approval_model_ref(self) -> str | None:
        if self._phase is not ProductionHostPhase.RUNNING:
            return None
        assembly = self._assembly
        ref = assembly.composition.settings_store.load().default_approval_model_ref
        if ref is None or not any(item.route.model_option_ref == ref for item in assembly.provider_routes):
            return None
        try:
            require_approval_model(assembly.control_plane_plan.model_options, ref)
        except ModelOptionError:
            return None
        return ref

    def review_interactive_action(self, *, model_ref, review, is_current, record=None, deadline=None):
        # Tool authorization can run while stop holds the host lock and joins
        # the scheduler. The review lane closes admission independently.
        application = self._application
        if self._phase is not ProductionHostPhase.RUNNING or application is None:
            raise ApprovalReviewUnavailable()
        return self._approval_reviews.submit(application, model_ref=model_ref, review=review,
                                             is_current=is_current, record=record, deadline=deadline)

    def interactive_voice_model_catalog(self):
        if self._phase is not ProductionHostPhase.RUNNING:
            return None
        return self._assembly.control_plane_plan.model_options

    def interactive_voice_model_ref(self, operation: Operation, *, select_model_ref) -> str | None:
        if (self._phase is not ProductionHostPhase.RUNNING
                or operation not in {Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH}):
            return None
        assembly = self._assembly
        legacy = assembly.composition.settings_store.load().role_default_model_refs.for_role(operation.value)
        ref = select_model_ref(operation.value, legacy, assembly.control_plane_plan.model_options)
        registration = next((item for item in assembly.provider_routes if item.route.model_option_ref == ref), None)
        if ref is None or registration is None:
            return None
        try:
            option = assembly.control_plane_plan.model_options.ensure_configurable(ref, role=operation.value)
        except ModelOptionError:
            return None
        cache = assembly.composition.shared_channel_cache
        if cache is not None:
            state = cache.fence.current()
            if state.status == "unavailable":
                return None
            if state.status == "ready":
                channel_id = registration.private_route_binding.channel_id
                channel = cache.providers.channel_for_dispatch(channel_id)
                grant = None if channel is None else cache.providers.grant_for_dispatch(channel)
                if grant is None or state.channel_grants.get(channel_id) != grant:
                    return None
        return ref if option.selectable else None

    def _admit_interactive_voice(self, **kwargs):
        from .interactive_voice import VoiceEffectError

        application = self._application
        if self._phase is not ProductionHostPhase.RUNNING or application is None:
            raise VoiceEffectError("runtime_unavailable")
        return application._admit_interactive_voice(**kwargs)

    def execute_interactive_voice(self, *, admission):
        from .interactive_voice import VoiceEffectError

        application = self._application
        if self._phase is not ProductionHostPhase.RUNNING or application is None:
            raise VoiceEffectError("runtime_unavailable")
        return application.execute_interactive_voice(admission=admission)

    def interactive_tool_refs(self) -> tuple[str, ...]:
        return tuple(item.descriptor_ref for item in self.interactive_tool_descriptors())

    def interactive_tool_descriptors(self):
        from .agent_runtime.runtime import eligible_tool_descriptors
        if self._phase is not ProductionHostPhase.RUNNING:
            return ()
        configuration = self._assembly.composition
        return eligible_tool_descriptors(
            configuration.tool_registry.management_snapshot, configuration.budget_policy,
        )

    def install_interactive_authority(self, validate_binding, *, sequence_transport=None, browser_transport=None) -> None:
        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING or self._application is None:
                raise ProductionHostError("interactive authority requires the active application")
            self._require_root_authority()
            self._application.install_interactive_authority(validate_binding, sequence_transport=sequence_transport,
                                                            browser_transport=browser_transport)

    def dispatch_interactive(self, *, binding, operation, request):
        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING or self._application is None:
                raise ProductionHostError("interactive application is not running")
            application = self._application
        return application.dispatch_interactive(binding=binding, operation=operation, request=request)

    def publish_provider_catalog(self, snapshot, *, shared_candidate=None, publication_guard=None,
                                 commit_cache=None) -> None:
        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING or self._application is None:
                raise ProductionHostError("provider catalog is not publishable")
            self._require_root_authority()
            assembly = self._assembly
            channels, registrations, options = prepare_provider_catalog_publication(
                assembly, snapshot, shared_candidate=shared_candidate,
            )
            replacement = replace(
                assembly, provider_catalog_snapshot=snapshot, provider_routes=registrations,
                provider_runtime_plan=assembly.provider_runtime_plan.model_copy(update={"channels_config": channels}),
                control_plane_plan=KernelControlPlanePlan(
                    config_dir=assembly.control_plane_plan.config_dir,
                    model_options=options, name_catalog=assembly.control_plane_plan.name_catalog,
                    consultation_policies=dict(assembly.control_plane_plan.consultation_policies),
                ),
            )
            with nullcontext() if publication_guard is None else publication_guard():
                self._application.publish_provider_catalog(
                    channels=channels, registrations=registrations, model_options=options,
                    catalog_identity=(snapshot.catalog_revision, snapshot.catalog_sha256),
                )
                if commit_cache is not None:
                    commit_cache()
                self._assembly = replacement

    def reconfiguration_live_task_count(self) -> int:
        """Read live task ownership while an external adapter holds admission closed."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise ProductionHostError(
                    "production task activity is not available"
                )
            if self._application is None:
                raise ProductionHostError("production task activity is not available")
            return self._application.reconfiguration_live_task_count()

    def preflight_persisted_rebuild(self) -> int:
        """Validate the persisted settings before retiring this usable host."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise ProductionHostError(
                    "production rebuild preflight requires a running host"
                )
            self._require_root_authority()
            try:
                settings = self._assembly.composition.settings_store.load()
                validate_workbench_v2_production_settings(
                    settings,
                    self._assembly.control_plane_plan.model_options,
                )
            except (ControlSettingsError, ProductionConfigError) as error:
                raise ProductionHostError(
                    "persisted production settings cannot rebuild the running host"
                ) from error
            return settings.revision

    @property
    def terminal_zero_active(self) -> bool:
        """Whether this consumed host has proven that no runtime ownership remains."""

        with self._lock:
            if not self._runtime_terminal_zero_active():
                return False
            return bool(
                not self._owns_root_authority or self._root_authority is None
            )

    @staticmethod
    def _provider_is_prepared_unowned(provider: object) -> bool:
        """Permit prepared-host disposal only before kernel ownership exists."""

        missing = object()
        return bool(
            getattr(provider, "_owner", missing) is None
            and getattr(provider, "_phase", missing) == "prepared"
        )

    @staticmethod
    def _provider_is_retired_unowned(provider: object) -> bool:
        missing = object()
        return bool(
            getattr(provider, "_owner", missing) is None
            and getattr(provider, "_phase", missing) == "retired"
        )

    def _project_application_lifecycle(
        self,
        application: WorkbenchV2ApplicationPort,
    ) -> str:
        """Project the kernel's exact phase without inventing host recovery state."""

        try:
            application_phase = application.lifecycle_phase
        except Exception as error:
            self._phase = ProductionHostPhase.FAILED
            raise ProductionHostError(
                "production application lifecycle phase became unreadable"
            ) from error
        host_phase = {
            "active": ProductionHostPhase.RUNNING,
            "stopping": ProductionHostPhase.STOPPING,
            "stopped": ProductionHostPhase.STOPPED,
            "failed": ProductionHostPhase.FAILED,
        }.get(application_phase)
        if host_phase is None:
            self._phase = ProductionHostPhase.FAILED
            raise ProductionHostError(
                "production application returned a foreign lifecycle phase"
            )
        self._phase = host_phase
        return application_phase

    def start(self) -> WorkbenchV2PublishedPorts:
        with self._lock:
            if self._phase is not ProductionHostPhase.PREPARED:
                raise ProductionHostStartupError(
                    "production host startup is one-way and already consumed"
                )
            self._require_root_authority()
            self._phase = ProductionHostPhase.STARTING
            application: WorkbenchV2ApplicationPort | None = None
            try:
                assembly = self._assembly
                try:
                    current_catalog = ManagedCatalogAuthority(
                        assembly.control_plane_plan.config_dir.parent
                    ).load_snapshot()
                except ManagedCatalogError as error:
                    raise ProductionHostStartupError(
                        "production managed catalog is unavailable at startup"
                    ) from error
                if current_catalog != assembly.managed_catalog_snapshot:
                    raise ProductionHostStartupError(
                        "prepared production host belongs to a stale managed catalog"
                    )
                assembly.ocr_runtime_owner.open()
                application = create_workbench_v2_production_kernel(
                    composition=assembly.composition,
                    effect_queue=assembly.effect_queue,
                    provider_runtime_plan=assembly.provider_runtime_plan,
                    provider_routes=assembly.provider_routes,
                    provider_runtime_host=assembly.provider_runtime_host,
                    control_plane_plan=assembly.control_plane_plan,
                    standard_port_authority=assembly.standard_port_authority,
                    web_runtime_plan=assembly.web_runtime_plan,
                    tool_backends=assembly.tool_backends,
                    tool_backend_identity_authorities=(
                        assembly.tool_backend_identity_authorities
                    ),
                )
                self._application = application
                application.bind_provider_catalog_identity((
                    assembly.provider_catalog_snapshot.catalog_revision,
                    assembly.provider_catalog_snapshot.catalog_sha256,
                ))
                startup = application.startup()
                if startup.startup_state != "handoff_complete":
                    raise ProductionHostStartupError(
                        "production startup recovery did not complete its handoff"
                    )
                task_ports = {
                    name: application.issue_task_port(evidence=evidence)
                    for name, evidence in assembly.task_evidence_by_name.items()
                }
                control_ports = {
                    name: application.issue_control_port(evidence=evidence)
                    for name, evidence in assembly.control_evidence_by_name.items()
                }
                published = WorkbenchV2PublishedPorts(
                    task=task_ports,
                    control=control_ports,
                    startup_state=startup.startup_state,
                )
            except Exception as error:
                cleanup_errors: list[tuple[str, Exception]] = []
                application_cleanup_succeeded = False
                application_cleanup_retryable = False
                application_safe_for_ocr_stop = application is None
                if application is not None:
                    application_stop_error: Exception | None = None
                    try:
                        application.stop()
                    except Exception as cleanup:
                        application_stop_error = cleanup
                    try:
                        application_phase = self._project_application_lifecycle(
                            application
                        )
                    except Exception as cleanup:
                        cleanup_errors.append(("application.phase", cleanup))
                        if application_stop_error is not None:
                            cleanup_errors.append(
                                ("application.stop", application_stop_error)
                            )
                    else:
                        if application_phase in {"active", "stopping"}:
                            if application_stop_error is not None:
                                error.add_note(
                                    "production startup cleanup stop retained "
                                    f"application phase {application_phase}: "
                                    + type(application_stop_error).__name__
                                )
                            self._published = None
                            raise ProductionHostStartupError(
                                "production host startup failed while application "
                                "cleanup remains retryable"
                            ) from error
                        application_safe_for_ocr_stop = True
                        if application_stop_error is not None:
                            error.add_note(
                                "production startup cleanup stop reached "
                                f"{application_phase}: "
                                + type(application_stop_error).__name__
                            )

                    if self._phase is ProductionHostPhase.STOPPED:
                        try:
                            application.retire()
                        except Exception as cleanup:
                            cleanup_errors.append(("application.retire", cleanup))
                            try:
                                retirement_phase = (
                                    self._project_application_lifecycle(application)
                                )
                            except Exception as phase_cleanup:
                                cleanup_errors.append(
                                    ("application.retire.phase", phase_cleanup)
                                )
                            else:
                                application_cleanup_retryable = (
                                    retirement_phase == "stopped"
                                )
                        else:
                            self._application = None
                            application_cleanup_succeeded = True

                provider = self._assembly.provider_runtime_host
                if application is None:
                    if self._provider_is_prepared_unowned(provider):
                        # Kernel construction did not transfer ownership.  Release
                        # the prepared provider before reporting startup failure.
                        try:
                            provider._dispose_prepared()
                        except Exception as cleanup:
                            cleanup_errors.append(("provider", cleanup))
                    elif not self._provider_is_retired_unowned(provider):
                        cleanup_errors.append(
                            (
                                "provider",
                                ProductionHostError(
                                    "provider runtime host remained owned or failed"
                                ),
                            )
                        )
                elif (
                    not application_cleanup_succeeded
                    and self._provider_is_prepared_unowned(provider)
                ):
                    try:
                        provider._dispose_prepared()
                    except Exception as cleanup:
                        cleanup_errors.append(("provider", cleanup))

                if application_safe_for_ocr_stop:
                    try:
                        self._assembly.ocr_runtime_owner.stop()
                    except Exception as cleanup:
                        cleanup_errors.append(("ocr", cleanup))
                        application_cleanup_retryable = False
                self._published = None
                if not application_cleanup_retryable:
                    self._phase = ProductionHostPhase.FAILED
                if cleanup_errors:
                    error.add_note(
                        "production startup cleanup failures: "
                        + ", ".join(
                            f"{label}:{type(cleanup).__name__}"
                            for label, cleanup in cleanup_errors
                        )
                    )
                    raise ProductionHostStartupError(
                        "production host startup failed and cleanup was incomplete"
                    ) from error
                if self._runtime_terminal_zero_active():
                    try:
                        self._release_owned_root_authority()
                    except Exception as cleanup:
                        error.add_note(
                            "production root authority release failed: "
                            + type(cleanup).__name__
                        )
                        raise ProductionHostStartupError(
                            "production host startup failed and cleanup was incomplete"
                        ) from error
                if isinstance(error, ProductionHostStartupError):
                    raise
                raise ProductionHostStartupError(
                    "production host startup failed before port publication"
                ) from error
            self._published = published
            self._phase = ProductionHostPhase.RUNNING
            return published

    def native_process_diagnostics(self) -> dict[str, object]:
        """Read retained native ownership facts without probing the process."""
        return self._assembly.provider_runtime_host.native_process_diagnostics()

    def scheduling_diagnostics(self) -> dict[str, object]:
        """Read aggregate queue state from this host's existing runtime."""

        return self._assembly.provider_runtime_host.scheduling_diagnostics()

    def bind_managed_input_resolver(self, resolver: ProviderInputResolver) -> None:
        """Bind the trusted host resolver before the kernel owns provider runtime."""

        with self._lock:
            if self._phase is not ProductionHostPhase.PREPARED:
                raise ProductionHostError(
                    "production provider input resolver is frozen after startup"
                )
            self._assembly.provider_runtime_host.bind_managed_input_resolver(
                resolver
            )

    def release_managed_inputs(self, execution_id: str) -> None:
        """Release provider copies after a terminal report ACK is durable."""

        with self._lock:
            if self._phase not in {
                ProductionHostPhase.RUNNING,
                ProductionHostPhase.STOPPED,
            }:
                raise ProductionHostError(
                    "production provider inputs cannot be released now"
                )
            self._assembly.provider_runtime_host.release_managed_inputs(
                execution_id
            )

    def record_task_release_probe(
        self,
        execution_id: str,
        *,
        resource: str,
        phase: str,
        outcome: str,
    ) -> None:
        """Fail-open diagnostic write to an already armed exact Task capture."""

        with self._lock:
            application = self._application
        if application is None:
            return
        try:
            application.record_task_release_probe(
                execution_id,
                resource=resource,
                phase=phase,
                outcome=outcome,
            )
        except Exception:
            return

    def dispatch_trusted_host_task(
        self,
        *,
        caller: StandardTaskCallerGrant,
        payload: Mapping[str, object],
        tool_attachment=None,
        plugin_plan=None,
        beichen_skill_access=None,
    ) -> StandardTaskResponse:
        """Dispatch a Task for an identity already authenticated by this host."""

        with self._lock:
            if (
                self._phase is not ProductionHostPhase.RUNNING
                or self._application is None
            ):
                raise ProductionHostError("production Task runtime is not available")
            application = self._application
        return application.dispatch_trusted_host_task(caller=caller, payload=payload,
            **({"tool_attachment": tool_attachment} if tool_attachment is not None else {}),
            **({"plugin_plan": plugin_plan} if plugin_plan is not None else {}),
            **({"beichen_skill_access": beichen_skill_access} if beichen_skill_access is not None else {}))

    def trusted_task_binding(self, execution_id: str) -> tuple[object, str, str | None]:
        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING or self._application is None:
                raise ProductionHostError("production Task runtime is not available")
            application = self._application
        return application.trusted_task_binding(execution_id)

    def read_trusted_component_delivered_image(self, *, caller, request):
        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING or self._application is None:
                raise ProductionHostError("production Task runtime is not available")
            application = self._application
        return application.read_trusted_component_delivered_image(caller=caller, request=request)

    @property
    def ocr_registry(self) -> WorkbenchOcrRegistry:
        """Return the single registry already owned by this production assembly."""

        with self._lock:
            if (
                self._phase is not ProductionHostPhase.RUNNING
                or not self._assembly.ocr_runtime_owner.opened
            ):
                raise ProductionHostError("production OCR runtime is not available")
            return self._assembly.ocr_runtime_owner.registry

    @property
    def ocr_snapshot_pins(self) -> set[tuple[str, str]]:
        """Preserve the management-frozen OCR asset while public tasks are active."""

        with self._lock:
            snapshot = self._assembly.ocr_runtime_owner.components.pp_asset_snapshot
            if snapshot is None:
                return set()
            return {(snapshot.model_id, snapshot.model_digest_sha256)}

    def resolve_ocr_chat_route(
        self,
        _payload: Mapping[str, object],
    ) -> dict[str, str]:
        """Freeze the selected vision route, or the image-capable chat default."""

        with self._lock:
            if self._phase is not ProductionHostPhase.RUNNING:
                raise WorkbenchOcrError("llm.workbench.runtime_not_started")
            assembly = self._assembly
            settings = assembly.composition.settings_store.load()
            model_ref = settings.role_default_model_refs.vision or settings.default_main_model_ref
            if model_ref is None:
                raise WorkbenchOcrError(
                    "llm.workbench.v2.vision_model_unavailable"
                )
            try:
                option = assembly.control_plane_plan.model_options.option(model_ref)
            except Exception as error:
                raise WorkbenchOcrError(
                    "llm.workbench.v2.vision_model_unavailable"
                ) from error
            chat_operation = ROLE_OPERATIONS["chat"]
            if (
                not option.selectable or option.private_route_binding.reviewer_only
                or not {chat_operation, "image_understanding"}.intersection(item.value for item in option.operations)
                or "vision_input" not in option.capabilities
            ):
                raise WorkbenchOcrError(
                    "llm.workbench.v2.vision_model_unavailable"
                )
            binding = option.private_route_binding
            return {
                "channel_id": binding.channel_id,
                "model_id": binding.model_id,
                "definition_fingerprint": binding.definition_fingerprint,
            }

    def execute_ocr_chat_forward(
        self,
        payload: dict[str, object],
        cancellation: threading.Event,
    ) -> dict[str, object]:
        """Run the existing OCR chat-forward bridge on the kernel-owned provider."""

        with self._lock:
            if (
                self._phase is not ProductionHostPhase.RUNNING
                or self._application is None
            ):
                raise WorkbenchOcrError("llm.workbench.runtime_not_started")
            route = payload.get("route")
            if not isinstance(route, dict):
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.chat_route_unavailable"
                )
            registration = next(
                (
                    item
                    for item in self._assembly.provider_routes
                    if item.private_route_binding.channel_id
                    == route.get("channel_id")
                    and item.private_route_binding.model_id
                    == route.get("model_id")
                    and item.private_route_binding.definition_fingerprint
                    == route.get("definition_fingerprint")
                ),
                None,
            )
            if registration is None:
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.chat_route_unavailable"
                )
            application = self._application
        # The issued port pins lifecycle ownership through staging and inference.
        # Holding the host lock through either would block provider publication.
        return application.execute_ocr_chat_forward(
            route=registration.route, payload=payload, cancellation=cancellation,
        )

    def complete_ocr_chat_forward(self, task_id: str) -> None:
        """Confirm that one OCR chat result is durable and release its transport."""

        with self._lock:
            if (
                self._phase is not ProductionHostPhase.RUNNING
                or self._application is None
            ):
                raise WorkbenchOcrError("llm.workbench.runtime_not_started")
            application = self._application
        application.complete_ocr_chat_inline(task_id=task_id)

    def stop(self) -> None:
        with self._lock:
            if self._phase is ProductionHostPhase.STOPPED:
                return
            if self._phase is ProductionHostPhase.PREPARED:
                self._approval_reviews.close()
                try:
                    self._assembly.ocr_runtime_owner.stop()
                except Exception:
                    self._phase = ProductionHostPhase.FAILED
                    raise
                self._phase = ProductionHostPhase.STOPPED
                return
            if self._phase in {
                ProductionHostPhase.STARTING,
                ProductionHostPhase.RETIRING,
            }:
                raise ProductionHostError(
                    "production host lifecycle operation is already in progress"
                )
            if self._phase in {
                ProductionHostPhase.FAILED,
                ProductionHostPhase.RETIRED,
            }:
                raise ProductionHostError(
                    "production host cannot stop from its terminal phase"
                )
            application = self._application
            if application is None:
                self._published = None
                self._phase = ProductionHostPhase.FAILED
                raise ProductionHostError(
                    "running production host lost its application owner"
                )
            if self._phase is ProductionHostPhase.RUNNING:
                self._phase = ProductionHostPhase.STOPPING
            self._approval_reviews.close()
            application_error: Exception | None = None
            try:
                application.stop()
            except Exception as error:
                application_error = error

            try:
                application_phase = self._project_application_lifecycle(
                    application
                )
            except Exception as phase_error:
                if application_error is not None:
                    application_error.add_note(
                        "production application lifecycle phase became unreadable: "
                        + type(phase_error).__name__
                    )
                    raise application_error
                raise ProductionHostError(
                    "production application lifecycle phase became unreadable"
                ) from phase_error

            if application_phase in {"active", "stopping"}:
                if application_error is not None:
                    raise application_error
                raise ProductionHostError(
                    "production application stop returned before lifecycle completion"
                )

            if application_phase == "failed":
                try:
                    self._assembly.ocr_runtime_owner.stop()
                except Exception as ocr_error:
                    if application_error is not None:
                        application_error.add_note(
                            "production OCR owner stop also failed: "
                            + type(ocr_error).__name__
                        )
                    else:
                        application_error = ocr_error
                if application_error is not None:
                    raise application_error
                raise ProductionHostError(
                    "production application entered its failed phase during stop"
                )
            try:
                self._assembly.ocr_runtime_owner.stop()
            except Exception as ocr_error:
                if application_error is not None:
                    application_error.add_note(
                        "production OCR owner stop also failed: "
                        + type(ocr_error).__name__
                    )
                    self._phase = ProductionHostPhase.FAILED
                    raise application_error
                self._phase = ProductionHostPhase.FAILED
                raise
            if application_error is not None:
                self._published = None
                self._phase = ProductionHostPhase.STOPPED
                raise application_error
            self._published = None
            self._phase = ProductionHostPhase.STOPPED

    def _complete_terminal_retirement(self) -> None:
        self._published = None
        self._application = None
        self._phase = ProductionHostPhase.RETIRED
        try:
            self._release_owned_root_authority()
        except Exception as error:
            self._phase = ProductionHostPhase.FAILED
            raise ProductionHostError(
                "production root authority release failed after retirement"
            ) from error

    def retire(self) -> None:
        """Permanently release one stopped zero-active kernel and its ports."""

        with self._lock:
            if self._phase is ProductionHostPhase.RETIRED:
                return
            if self._phase is not ProductionHostPhase.STOPPED:
                raise ProductionHostError(
                    "production host must be stopped before terminal retirement"
                )
            application = self._application
            self._phase = ProductionHostPhase.RETIRING
            if not self._assembly.ocr_runtime_owner.closed:
                self._phase = ProductionHostPhase.FAILED
                raise ProductionHostError(
                    "production OCR owner remained open after host stop"
                )
            if application is None:
                provider = self._assembly.provider_runtime_host
                if self._provider_is_retired_unowned(provider):
                    self._complete_terminal_retirement()
                    return
                if not self._provider_is_prepared_unowned(provider):
                    self._phase = ProductionHostPhase.FAILED
                    raise ProductionHostError(
                        "prepared provider runtime host is no longer disposable"
                    )
                try:
                    provider._dispose_prepared()
                except Exception:
                    self._phase = ProductionHostPhase.FAILED
                    raise
                self._complete_terminal_retirement()
                return
            try:
                application.retire()
            except Exception as error:
                try:
                    self._project_application_lifecycle(application)
                except Exception as phase_error:
                    error.add_note(
                        "production application retirement phase became unreadable: "
                        + type(phase_error).__name__
                    )
                raise
            self._complete_terminal_retirement()

    def __copy__(self):
        raise TypeError("production host cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("production host cannot be copied")

    def __reduce__(self):
        raise TypeError("production host cannot be serialized")


def prepare_workbench_v2_production_host(
    *,
    roots: WorkbenchRoots,
    task_callers: Mapping[str, StandardTaskCallerGrant],
    control_callers: Mapping[str, StandardControlCallerGrant],
    managed_non_web_tools: ManagedNonWebToolBundle | None = None,
    task_port_non_web_tool_refs: Mapping[str, tuple[str, ...]] | None = None,
    expose_managed_web_tools: bool = True,
    task_port_web_enabled: Mapping[str, bool] | None = None,
    standard_port_authority: StandardPortAuthorityRegistry | None = None,
    task_evidence_by_name: Mapping[str, StandardTaskPortEvidence] | None = None,
    control_evidence_by_name: Mapping[str, StandardControlPortEvidence] | None = None,
    expected_managed_catalog_snapshot: ManagedCatalogSnapshot | None = None,
    trusted_host_origin_authenticator: TrustedOriginAuthenticator | None = None,
    checked_at_unix_ms: int | None = None,
    _root_authority: _WorkbenchV2ProductionRootAuthority | None = None,
    _native_module_task_port_ref: str | None = None,
) -> WorkbenchV2ProductionHost:
    if _root_authority is None:
        root_authority = _WorkbenchV2ProductionRootAuthority.acquire(
            roots.data_root
        )
        owns_root_authority = True
    else:
        if type(_root_authority) is not _WorkbenchV2ProductionRootAuthority:
            raise ProductionHostError(
                "production root authority evidence is invalid"
            )
        _root_authority.require(roots.data_root)
        root_authority = _root_authority
        owns_root_authority = False
    try:
        if roots.runtime_instance_ref is not None:
            begin_clean_runtime_instance(
                roots.data_root,
                runtime_instance_ref=roots.runtime_instance_ref,
            )
        assembly = assemble_workbench_v2_production_config(
            roots=roots,
            task_callers=task_callers,
            control_callers=control_callers,
            managed_non_web_tools=managed_non_web_tools,
            task_port_non_web_tool_refs=task_port_non_web_tool_refs,
            expose_managed_web_tools=expose_managed_web_tools,
            task_port_web_enabled=task_port_web_enabled,
            standard_port_authority=standard_port_authority,
            task_evidence_by_name=task_evidence_by_name,
            control_evidence_by_name=control_evidence_by_name,
            expected_managed_catalog_snapshot=expected_managed_catalog_snapshot,
            trusted_host_origin_authenticator=trusted_host_origin_authenticator,
            checked_at_unix_ms=checked_at_unix_ms,
            _native_module_task_port_ref=_native_module_task_port_ref,
        )
        return WorkbenchV2ProductionHost(
            assembly,
            _root_authority=root_authority,
            _owns_root_authority=owns_root_authority,
        )
    except Exception as error:
        if owns_root_authority:
            try:
                root_authority.close()
            except Exception as cleanup:
                error.add_note(
                    "production root authority cleanup failed: "
                    + type(cleanup).__name__
                )
        raise


__all__ = [
    "ProductionHostError",
    "ProductionHostPhase",
    "ProductionHostStartupError",
    "WorkbenchV2ProductionHost",
    "WorkbenchV2PublishedPorts",
    "prepare_workbench_v2_production_host",
]
