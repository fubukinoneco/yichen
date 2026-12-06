from __future__ import annotations

import re
import threading
import time
import weakref
from collections.abc import Callable, Mapping
from enum import StrEnum
from types import MappingProxyType

from ..bootstrap_roots import WorkbenchRoots
from .contracts import canonical_sha256
from .managed_package_declarations import (
    BROWSER_SERVICE_ENTRY_REF,
    browser_service_managed_package_declaration,
)
from .managed_runtime import (
    ManagedRuntimeMaterialization,
    ManagedRuntimeMaterializer,
    ManagedRuntimeSnapshot,
)
from .management_catalog import (
    ManagedCatalogApplyReceipt,
    ManagedCatalogAuthority,
    ManagedCatalogError,
    ManagedCatalogIdempotencyConflict,
    ManagedCatalogRevisionConflict,
    ManagedCatalogSnapshot,
    ManagedCatalogMutation,
    PutMCPMutation,
    PutSkillMutation,
    PutToolPackageMutation,
    RemoveCatalogEntryMutation,
    SetCatalogEntryEnabledMutation,
    catalog_mutation_request_sha256,
)
from .production_host import (
    ProductionHostError,
    ProductionHostPhase,
    WorkbenchV2ProductionHost,
    _WorkbenchV2ProductionRootAuthority,
    prepare_workbench_v2_production_host,
)
from .standard_control_port import (
    HOST_MANAGED_CONTROL_COMMAND_REFS,
    control_command_id,
    parse_standard_control_request,
)
from .standard_port_authority import (
    StandardControlPortEvidence,
    StandardPortAuthorityRegistry,
)
from .standard_port_contracts import (
    CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
    CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
    ControlTaskScope,
    ManagedCatalogReconfigurationDisposition,
    StandardControlCallerGrant,
    StandardControlCatalogResponse,
    StandardControlManagedCatalogGetRequest,
    StandardControlManagedCatalogGetResponse,
    StandardControlManagedCatalogReconfigureRequest,
    StandardControlManagedCatalogReconfigureResponse,
    StandardControlResponse,
    StandardControlUnavailableResponse,
    StandardPortAuthorizationError,
    StandardPortError,
    StandardTaskCallerGrant,
)


_ENTRY_REF_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"
_BROWSER_BOOTSTRAP_COMMAND_PREFIX = "control.catalog.bootstrap.browser-service.v2"


class ReconfigurationCoordinatorError(RuntimeError):
    pass


class ReconfigurationCoordinatorPhase(StrEnum):
    PREPARED = "prepared"
    STARTING = "starting"
    RUNNING = "running"
    RECONFIGURING = "reconfiguring"
    DEGRADED = "degraded"
    CLOSED = "closed"


class WorkbenchV2StableControlPort:
    """Opaque host-level Control facade that survives kernel replacement."""

    __slots__ = ("__weakref__",)

    def call(self, payload: Mapping[str, object]) -> StandardControlResponse:
        return _invoke_stable_control_port(self, payload=payload)

    def __copy__(self):
        raise TypeError("stable Control port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("stable Control port cannot be copied")

    def __reduce__(self):
        raise TypeError("stable Control port cannot be serialized")

    def __reduce_ex__(self, protocol):
        del protocol
        raise TypeError("stable Control port cannot be serialized")


_STABLE_CONTROL_LOCK = threading.RLock()
_STABLE_CONTROL_BINDINGS: weakref.WeakKeyDictionary[
    object,
    tuple[
        weakref.ReferenceType["WorkbenchV2ReconfigurationCoordinator"],
        str,
        StandardControlPortEvidence,
    ],
] = weakref.WeakKeyDictionary()


def _issue_stable_control_port(
    coordinator: "WorkbenchV2ReconfigurationCoordinator",
    *,
    name: str,
    evidence: StandardControlPortEvidence,
) -> WorkbenchV2StableControlPort:
    port = WorkbenchV2StableControlPort()
    with _STABLE_CONTROL_LOCK:
        _STABLE_CONTROL_BINDINGS[port] = (weakref.ref(coordinator), name, evidence)
    return port


def _invoke_stable_control_port(
    port: WorkbenchV2StableControlPort,
    *,
    payload: Mapping[str, object],
) -> StandardControlResponse:
    with _STABLE_CONTROL_LOCK:
        binding = _STABLE_CONTROL_BINDINGS.get(port)
    if type(port) is not WorkbenchV2StableControlPort or binding is None:
        raise ReconfigurationCoordinatorError("stable Control port is dormant")
    coordinator = binding[0]()
    if coordinator is None:
        raise ReconfigurationCoordinatorError("stable Control port is dormant")
    return coordinator._invoke_control(binding[1], binding[2], payload)


class WorkbenchV2CoordinatorPublishedPorts:
    """Stable Control publication plus the current kernel's narrow Task ports."""

    __slots__ = ("_coordinator_ref",)

    def __init__(self, coordinator: "WorkbenchV2ReconfigurationCoordinator") -> None:
        self._coordinator_ref = weakref.ref(coordinator)

    def _coordinator(self) -> "WorkbenchV2ReconfigurationCoordinator":
        coordinator = self._coordinator_ref()
        if coordinator is None:
            raise ReconfigurationCoordinatorError("coordinator publication is dormant")
        return coordinator

    @property
    def startup_state(self) -> str:
        return self._coordinator()._startup_state()

    @property
    def task_names(self) -> tuple[str, ...]:
        return self._coordinator()._task_names

    @property
    def control_names(self) -> tuple[str, ...]:
        return self._coordinator()._control_names

    def task_port(self, name: str):
        return self._coordinator()._current_task_port(name)

    def control_port(self, name: str) -> WorkbenchV2StableControlPort:
        return self._coordinator()._stable_control_port(name)

    def __copy__(self):
        raise TypeError("coordinator ports cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("coordinator ports cannot be copied")

    def __reduce__(self):
        raise TypeError("coordinator ports cannot be serialized")


class WorkbenchV2ReconfigurationCoordinator:
    """Single host owner for zero-active managed-catalog replacement."""

    __slots__ = (
        "_catalog_authority",
        "_clock",
        "_control_callers",
        "_control_evidence",
        "_control_names",
        "_current_host",
        "_current_materialization",
        "_ever_activated",
        "_lock",
        "_materializer",
        "_operation_local",
        "_phase",
        "_ports",
        "_roots",
        "_root_authority",
        "_stable_control_ports",
        "_standard_port_authority",
        "_task_callers",
        "_task_evidence",
        "_task_names",
        "_task_port_catalog_entry_refs",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        roots: WorkbenchRoots,
        task_callers: Mapping[str, StandardTaskCallerGrant],
        control_callers: Mapping[str, StandardControlCallerGrant],
        materializer: ManagedRuntimeMaterializer,
        task_port_catalog_entry_refs: Mapping[str, tuple[str, ...]] | None = None,
        clock: Callable[[], int] | None = None,
    ) -> None:
        if type(roots) is not WorkbenchRoots or type(materializer) is not ManagedRuntimeMaterializer:
            raise ReconfigurationCoordinatorError("coordinator production input is invalid")
        tasks = self._normalize_callers(
            task_callers,
            expected=StandardTaskCallerGrant,
            kind="Task",
        )
        controls = self._normalize_callers(
            control_callers,
            expected=StandardControlCallerGrant,
            kind="Control",
        )
        management = tuple(
            grant
            for grant in controls.values()
            if grant.task_scope is ControlTaskScope.WORKBENCH_MANAGEMENT
        )
        if not any(
            CONTROL_MANAGED_CATALOG_READ_AUTHORITY in grant.authority_refs
            for grant in management
        ) or not any(
            CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY in grant.authority_refs
            for grant in management
        ):
            raise ReconfigurationCoordinatorError(
                "coordinator requires durable management read and write authority"
            )
        allowed_task_ports = {
            task_port_ref
            for grant in tasks.values()
            for task_port_ref in grant.allowed_task_port_refs
        }
        policy = dict(task_port_catalog_entry_refs or {})
        if any(task_port_ref not in allowed_task_ports for task_port_ref in policy):
            raise ReconfigurationCoordinatorError(
                "managed tool policy names an unregistered Task port"
            )
        for entry_refs in policy.values():
            if (
                type(entry_refs) is not tuple
                or entry_refs != tuple(sorted(set(entry_refs)))
                or any(re.fullmatch(_ENTRY_REF_PATTERN, ref) is None for ref in entry_refs)
            ):
                raise ReconfigurationCoordinatorError(
                    "managed tool policy entry refs are not sorted and unique"
                )
        self._roots = roots
        self._task_callers = MappingProxyType(tasks)
        self._control_callers = MappingProxyType(controls)
        self._task_names = tuple(tasks)
        self._control_names = tuple(controls)
        self._task_port_catalog_entry_refs = MappingProxyType(policy)
        self._materializer = materializer
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)
        self._lock = threading.RLock()
        self._operation_local = threading.local()
        self._current_host: WorkbenchV2ProductionHost | None = None
        self._current_materialization: ManagedRuntimeMaterialization | None = None
        self._ever_activated = False
        self._phase = ReconfigurationCoordinatorPhase.PREPARED
        root_authority = _WorkbenchV2ProductionRootAuthority.acquire(
            roots.data_root
        )
        self._root_authority: _WorkbenchV2ProductionRootAuthority | None = (
            root_authority
        )
        try:
            authority = StandardPortAuthorityRegistry()
            self._task_evidence = MappingProxyType(
                {
                    name: authority.register_task(tasks[name])
                    for name in self._task_names
                }
            )
            self._control_evidence = MappingProxyType(
                {
                    name: authority.register_control(controls[name])
                    for name in self._control_names
                }
            )
            authority.seal()
            authority._bind_management_coordinator(self)
            self._standard_port_authority = authority
            self._stable_control_ports = MappingProxyType(
                {
                    name: _issue_stable_control_port(
                        self,
                        name=name,
                        evidence=self._control_evidence[name],
                    )
                    for name in self._control_names
                }
            )
            self._ports = WorkbenchV2CoordinatorPublishedPorts(self)
            self._catalog_authority = ManagedCatalogAuthority(roots.data_root)
            self._catalog_authority.initialize()
        except Exception as error:
            self._root_authority = None
            try:
                root_authority.close()
            except Exception as cleanup:
                error.add_note(
                    "coordinator root authority cleanup failed: "
                    + type(cleanup).__name__
                )
            raise

    @staticmethod
    def _normalize_callers(grants: Mapping[str, object], *, expected: type, kind: str):
        if not isinstance(grants, Mapping) or not grants:
            raise ReconfigurationCoordinatorError(
                f"coordinator requires at least one {kind} caller"
            )
        normalized = {}
        for name, grant in grants.items():
            if (
                not isinstance(name, str)
                or not name
                or name != name.strip()
                or len(name) > 128
                or any(ord(character) < 33 or ord(character) > 126 for character in name)
                or type(grant) is not expected
            ):
                raise ReconfigurationCoordinatorError(
                    f"coordinator {kind} caller registration is invalid"
                )
            normalized[name] = grant
        return {name: normalized[name] for name in sorted(normalized)}

    @property
    def phase(self) -> ReconfigurationCoordinatorPhase:
        with self._lock:
            return self._phase

    def _require_root_authority(self) -> _WorkbenchV2ProductionRootAuthority:
        authority = self._root_authority
        if authority is None:
            raise ReconfigurationCoordinatorError(
                "coordinator production root authority is unavailable"
            )
        try:
            authority.require(self._roots.data_root)
        except ProductionHostError as error:
            raise ReconfigurationCoordinatorError(
                "coordinator production root authority is unavailable"
            ) from error
        return authority

    @property
    def published_ports(self) -> WorkbenchV2CoordinatorPublishedPorts:
        with self._lock:
            self._require_root_authority()
            if self._phase not in {
                ReconfigurationCoordinatorPhase.RUNNING,
                ReconfigurationCoordinatorPhase.DEGRADED,
            } or not self._ever_activated:
                raise ReconfigurationCoordinatorError(
                    "coordinator ports are not published"
                )
            return self._ports

    def start(self) -> WorkbenchV2CoordinatorPublishedPorts:
        with self._lock:
            self._require_root_authority()
            if self._phase is ReconfigurationCoordinatorPhase.RUNNING:
                return self._ports
            if self._phase not in {
                ReconfigurationCoordinatorPhase.PREPARED,
                ReconfigurationCoordinatorPhase.DEGRADED,
            }:
                raise ReconfigurationCoordinatorError(
                    "coordinator startup is unavailable in its current phase"
                )
            self._phase = ReconfigurationCoordinatorPhase.STARTING
            try:
                browser_mutation = browser_service_managed_package_declaration(
                    self._roots.resource_root
                ).mutation
                if self._current_host is None:
                    self._seed_browser_at_proven_zero(browser_mutation)
                    self._start_exact_current_catalog()
                elif self._current_host.phase is not ProductionHostPhase.RUNNING:
                    raise ReconfigurationCoordinatorError(
                        "coordinator retained a non-running production host"
                    )
                else:
                    catalog = self._catalog_authority.load_snapshot()
                    existing = next(
                        (
                            entry
                            for entry in catalog.entries
                            if entry.entry_ref == BROWSER_SERVICE_ENTRY_REF
                        ),
                        None,
                    )
                    if existing != browser_mutation.entry:
                        raise ReconfigurationCoordinatorError(
                            "running host browser.service declaration drifted"
                        )
            except Exception as error:
                try:
                    self._retire_current_host()
                except Exception as cleanup:
                    error.add_note(
                        "coordinator startup retirement failed: "
                        + type(cleanup).__name__
                    )
                self._phase = ReconfigurationCoordinatorPhase.DEGRADED
                raise
            self._phase = ReconfigurationCoordinatorPhase.RUNNING
            return self._ports

    def _start_exact_current_catalog(self) -> None:
        root_authority = self._require_root_authority()
        materialization = self._materializer.materialize(
            catalog_authority=self._catalog_authority
        )
        task_tool_refs = self._materialized_task_tool_refs(materialization)
        candidate = prepare_workbench_v2_production_host(
            roots=self._roots,
            task_callers=self._task_callers,
            control_callers=self._control_callers,
            managed_non_web_tools=materialization.bundle,
            task_port_non_web_tool_refs=task_tool_refs,
            standard_port_authority=self._standard_port_authority,
            task_evidence_by_name=self._task_evidence,
            control_evidence_by_name=self._control_evidence,
            expected_managed_catalog_snapshot=materialization.catalog,
            checked_at_unix_ms=self._now(),
            _root_authority=root_authority,
        )
        try:
            candidate.start()
            identity = candidate.runtime_publication_identity()
            if identity[:2] != (
                materialization.snapshot.catalog_revision,
                materialization.snapshot.catalog_sha256,
            ):
                raise ReconfigurationCoordinatorError(
                    "started runtime differs from its managed catalog"
                )
        except Exception as error:
            if not self._dispose_candidate(candidate, primary=error):
                self._current_host = candidate
                self._current_materialization = None
                raise ReconfigurationCoordinatorError(
                    "replacement host cleanup lacks terminal zero-active proof"
                ) from error
            raise
        self._current_host = candidate
        self._current_materialization = materialization
        self._ever_activated = True

    def _seed_browser_at_proven_zero(
        self,
        mutation: PutToolPackageMutation,
    ) -> None:
        self._require_root_authority()
        if self._current_host is not None:
            raise ReconfigurationCoordinatorError(
                "browser.service bootstrap requires zero active host ownership"
            )
        catalog = self._catalog_authority.load_snapshot()
        existing = next(
            (
                entry
                for entry in catalog.entries
                if entry.entry_ref == BROWSER_SERVICE_ENTRY_REF
            ),
            None,
        )
        if existing == mutation.entry:
            return
        if existing is not None:
            raise ReconfigurationCoordinatorError(
                "browser.service catalog declaration conflicts with its release"
            )
        request_sha256 = catalog_mutation_request_sha256(
            expected_revision=catalog.catalog_revision,
            mutation=mutation,
        )
        command_ref = f"{_BROWSER_BOOTSTRAP_COMMAND_PREFIX}.{request_sha256}"
        seeded, _receipt, _replayed = self._catalog_authority.apply_mutation(
            mutation,
            expected_revision=catalog.catalog_revision,
            command_ref=command_ref,
            request_sha256=request_sha256,
            applied_at_unix_ms=self._now(),
        )
        if mutation.entry not in seeded.entries:
            raise ReconfigurationCoordinatorError(
                "browser.service durable bootstrap receipt did not seed its entry"
            )

    def _materialized_task_tool_refs(
        self,
        materialization: ManagedRuntimeMaterialization,
    ) -> Mapping[str, tuple[str, ...]]:
        by_entry = {item.entry_ref: item for item in materialization.snapshot.entries}
        return {
            task_port_ref: tuple(
                sorted(
                    {
                        descriptor_ref
                        for entry_ref in entry_refs
                        for descriptor_ref in (
                            by_entry[entry_ref].task_authorizable_descriptor_refs
                            if entry_ref in by_entry
                            else ()
                        )
                    }
                )
            )
            for task_port_ref, entry_refs in self._task_port_catalog_entry_refs.items()
        }

    def _retire_current_host(self) -> None:
        host = self._current_host
        if host is None:
            return
        if host.terminal_zero_active:
            self._current_host = None
            self._current_materialization = None
            return
        if host.phase in {
            ProductionHostPhase.RUNNING,
            ProductionHostPhase.STOPPING,
        }:
            try:
                host.stop()
            except Exception:
                if host.phase is not ProductionHostPhase.STOPPED:
                    raise
        if host.phase is ProductionHostPhase.STOPPED:
            host.retire()
        if not host.terminal_zero_active:
            raise ReconfigurationCoordinatorError(
                "production host did not prove terminal zero-active retirement"
            )
        self._current_host = None
        self._current_materialization = None

    @staticmethod
    def _dispose_candidate(
        host: WorkbenchV2ProductionHost,
        *,
        primary: Exception,
    ) -> bool:
        try:
            if host.phase in {
                ProductionHostPhase.PREPARED,
                ProductionHostPhase.RUNNING,
                ProductionHostPhase.STOPPING,
            }:
                host.stop()
            if host.phase is ProductionHostPhase.STOPPED:
                host.retire()
        except Exception as cleanup:
            primary.add_note(
                "replacement host cleanup failed: " + type(cleanup).__name__
            )
        return host.terminal_zero_active

    def _now(self) -> int:
        value = self._clock()
        if type(value) is not int or value < 0:
            raise ReconfigurationCoordinatorError("coordinator clock is invalid")
        return value

    def _startup_state(self) -> str:
        with self._lock:
            if self._phase is not ReconfigurationCoordinatorPhase.RUNNING:
                raise ReconfigurationCoordinatorError(
                    "coordinator startup handoff is not complete"
                )
            return "handoff_complete"

    def _current_task_port(self, name: str):
        with self._lock:
            if self._phase is not ReconfigurationCoordinatorPhase.RUNNING or self._current_host is None:
                raise ReconfigurationCoordinatorError("standard Task ports are dormant")
            return self._current_host.published_ports.task_port(name)

    def _stable_control_port(self, name: str) -> WorkbenchV2StableControlPort:
        try:
            return self._stable_control_ports[name]
        except KeyError as error:
            raise ReconfigurationCoordinatorError(
                "stable Control port name is not registered"
            ) from error

    def _invoke_control(
        self,
        name: str,
        evidence: StandardControlPortEvidence,
        payload: Mapping[str, object],
    ) -> StandardControlResponse:
        with self._lock:
            if self._phase is ReconfigurationCoordinatorPhase.CLOSED:
                raise ReconfigurationCoordinatorError("stable Control port is dormant")
            self._require_root_authority()
            if not self._ever_activated:
                raise ReconfigurationCoordinatorError(
                    "stable Control port was not published"
                )
            operation = (
                payload.get("operation") if isinstance(payload, Mapping) else None
            )
            if operation in HOST_MANAGED_CONTROL_COMMAND_REFS:
                if getattr(self._operation_local, "kernel_control_active", False):
                    raise ReconfigurationCoordinatorError(
                        "managed reconfiguration cannot run inside a kernel Control operation"
                    )
                caller = self._standard_port_authority.resolve_management_control(
                    evidence,
                    coordinator=self,
                )
                request = parse_standard_control_request(payload)
                if isinstance(request, StandardControlManagedCatalogGetRequest):
                    self._require_management_authority(
                        caller,
                        CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
                    )
                    catalog = self._catalog_authority.load_snapshot()
                    runtime, registry_sha256 = self._effective_runtime_projection(
                        catalog
                    )
                    return StandardControlManagedCatalogGetResponse(
                        catalog=catalog,
                        effective_runtime=runtime,
                        runtime_registry_sha256=registry_sha256,
                    )
                if not isinstance(
                    request,
                    StandardControlManagedCatalogReconfigureRequest,
                ):
                    raise ReconfigurationCoordinatorError(
                        "managed Control request type is inconsistent"
                    )
                self._require_management_authority(
                    caller,
                    CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
                )
                return self._reconfigure(request=request, caller=caller)

            request = parse_standard_control_request(payload)
            if (
                self._phase is not ReconfigurationCoordinatorPhase.RUNNING
                or self._current_host is None
                or self._current_host.phase is not ProductionHostPhase.RUNNING
            ):
                return StandardControlUnavailableResponse(
                    command_ref=request.operation,
                    error=self._public_error(
                        "control_kernel_unavailable",
                        "The current Workbench kernel is unavailable.",
                        retryable=True,
                    ),
                )
            port = self._current_host.published_ports.control_port(name)
            if getattr(self._operation_local, "kernel_control_active", False):
                raise ReconfigurationCoordinatorError(
                    "recursive kernel Control invocation is unavailable"
                )
            self._operation_local.kernel_control_active = True
            try:
                response = port.call(request.model_dump(mode="json"))
                if (
                    isinstance(response, StandardControlCatalogResponse)
                    and self._control_callers[name].task_scope
                    is ControlTaskScope.WORKBENCH_MANAGEMENT
                ):
                    return response.model_copy(
                        update={
                            "commands": tuple(
                                item.model_copy(update={"available": True})
                                if item.command_ref in HOST_MANAGED_CONTROL_COMMAND_REFS
                                else item
                                for item in response.commands
                            )
                        }
                    )
                return response
            finally:
                self._operation_local.kernel_control_active = False

    def _reconfigure(
        self,
        *,
        request: StandardControlManagedCatalogReconfigureRequest,
        caller: StandardControlCallerGrant,
    ) -> StandardControlManagedCatalogReconfigureResponse:
        self._require_root_authority()
        target_ref = self._target_entry_ref(request.mutation)
        command_ref = control_command_id(
            caller=caller,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
            target_ref=target_ref,
        )
        request_sha256 = catalog_mutation_request_sha256(
            expected_revision=request.expected_catalog_revision,
            mutation=request.mutation,
        )
        try:
            catalog, receipt, replayed = self._catalog_authority.preflight_mutation(
                request.mutation,
                expected_revision=request.expected_catalog_revision,
                command_ref=command_ref,
                request_sha256=request_sha256,
            )
        except ManagedCatalogError as error:
            return self._rejected_reconfiguration(
                request=request,
                catalog=self._catalog_authority.load_snapshot(),
                error=self._catalog_public_error(error),
            )

        if receipt is not None and self._runtime_matches_catalog(catalog):
            return self._completed_reconfiguration(
                request=request,
                catalog=catalog,
                receipt=receipt,
                command_ref=command_ref,
                request_sha256=request_sha256,
                disposition=ManagedCatalogReconfigurationDisposition.REPLAYED,
            )

        self._phase = ReconfigurationCoordinatorPhase.RECONFIGURING
        try:
            self._retire_current_host()
        except Exception:
            unchanged = self._catalog_authority.load_snapshot()
            if unchanged != catalog:
                raise ReconfigurationCoordinatorError(
                    "managed catalog changed before zero-active retirement"
                )
            self._phase = ReconfigurationCoordinatorPhase.DEGRADED
            error = self._public_error(
                "zero_active_retirement_failed",
                "The current Workbench kernel did not reach terminal zero-active retirement.",
                retryable=self._retirement_failure_is_retryable(),
            )
            if receipt is not None:
                return self._failed_rebuild(
                    request=request,
                    catalog=catalog,
                    receipt=receipt,
                    command_ref=command_ref,
                    request_sha256=request_sha256,
                    error=error,
                )
            return self._rejected_reconfiguration(
                request=request,
                catalog=catalog,
                error=error,
            )

        if receipt is None:
            try:
                catalog, receipt, apply_replayed = (
                    self._catalog_authority.apply_mutation(
                        request.mutation,
                        expected_revision=request.expected_catalog_revision,
                        command_ref=command_ref,
                        request_sha256=request_sha256,
                        applied_at_unix_ms=self._now(),
                    )
                )
                replayed = replayed or apply_replayed
            except ManagedCatalogError as error:
                self._phase = ReconfigurationCoordinatorPhase.DEGRADED
                return self._rejected_reconfiguration(
                    request=request,
                    catalog=self._catalog_authority.load_snapshot(),
                    error=self._catalog_public_error(error),
                )

        assert receipt is not None
        try:
            self._start_exact_current_catalog()
        except Exception:
            self._phase = ReconfigurationCoordinatorPhase.DEGRADED
            return self._failed_rebuild(
                request=request,
                catalog=self._catalog_authority.load_snapshot(),
                receipt=receipt,
                command_ref=command_ref,
                request_sha256=request_sha256,
                error=self._public_error(
                    "managed_runtime_rebuild_failed",
                    "The catalog was committed but the exact Workbench runtime did not start.",
                    retryable=self._current_host is None,
                ),
            )

        self._phase = ReconfigurationCoordinatorPhase.RUNNING
        disposition = (
            ManagedCatalogReconfigurationDisposition.REPLAYED
            if replayed
            else (
                ManagedCatalogReconfigurationDisposition.APPLIED
                if receipt.changed
                else ManagedCatalogReconfigurationDisposition.NO_CHANGE
            )
        )
        return self._completed_reconfiguration(
            request=request,
            catalog=catalog,
            receipt=receipt,
            command_ref=command_ref,
            request_sha256=request_sha256,
            disposition=disposition,
        )

    def close(self) -> None:
        with self._lock:
            if self._phase is ReconfigurationCoordinatorPhase.CLOSED:
                return
            try:
                self._retire_current_host()
            except Exception:
                self._phase = ReconfigurationCoordinatorPhase.DEGRADED
                raise
            authority = self._require_root_authority()
            try:
                authority.close()
            except Exception:
                self._phase = ReconfigurationCoordinatorPhase.DEGRADED
                raise
            self._root_authority = None
            self._phase = ReconfigurationCoordinatorPhase.CLOSED

    @staticmethod
    def _require_management_authority(
        caller: StandardControlCallerGrant,
        authority_ref: str,
    ) -> None:
        if authority_ref not in caller.authority_refs:
            raise StandardPortAuthorizationError(
                StandardPortError(
                    code="standard_port_unauthorized",
                    message="The standard-port authority evidence is invalid.",
                    retryable=False,
                )
            )

    @staticmethod
    def _target_entry_ref(mutation: ManagedCatalogMutation) -> str:
        if isinstance(mutation, (PutToolPackageMutation, PutMCPMutation)):
            return mutation.entry.entry_ref
        if isinstance(
            mutation,
            (PutSkillMutation, RemoveCatalogEntryMutation, SetCatalogEntryEnabledMutation),
        ):
            return mutation.entry_ref
        raise ReconfigurationCoordinatorError(
            "managed catalog mutation type is unsupported"
        )

    @staticmethod
    def _reconfiguration_ref(
        *,
        command_ref: str,
        request_sha256: str,
        receipt: ManagedCatalogApplyReceipt,
    ) -> str:
        return "reconfiguration:" + canonical_sha256(
            {
                "kind": "workbench-v2-zero-active-reconfiguration.v1",
                "command_ref": command_ref,
                "request_sha256": request_sha256,
                "receipt": receipt.model_dump(mode="json"),
            }
        )

    def _runtime_matches_catalog(self, catalog: ManagedCatalogSnapshot) -> bool:
        host = self._current_host
        if host is None or host.phase is not ProductionHostPhase.RUNNING:
            return False
        try:
            identity = host.runtime_publication_identity()
        except Exception:
            return False
        return identity[:2] == (
            catalog.catalog_revision,
            catalog.catalog_sha256,
        )

    def _effective_runtime_projection(
        self,
        catalog: ManagedCatalogSnapshot,
    ) -> tuple[ManagedRuntimeSnapshot | None, str | None]:
        host = self._current_host
        materialization = self._current_materialization
        if (
            host is None
            or host.phase is not ProductionHostPhase.RUNNING
            or materialization is None
        ):
            return None, None
        try:
            identity = host.runtime_publication_identity()
        except Exception as error:
            raise ReconfigurationCoordinatorError(
                "managed runtime publication identity is unavailable"
            ) from error
        snapshot = materialization.snapshot
        if (
            materialization.catalog != catalog
            or identity[:2]
            != (catalog.catalog_revision, catalog.catalog_sha256)
            or (snapshot.catalog_revision, snapshot.catalog_sha256)
            != (catalog.catalog_revision, catalog.catalog_sha256)
        ):
            raise ReconfigurationCoordinatorError(
                "managed runtime projection drifted from its desired catalog"
            )
        return snapshot, identity[2]

    def _completed_reconfiguration(
        self,
        *,
        request: StandardControlManagedCatalogReconfigureRequest,
        catalog: ManagedCatalogSnapshot,
        receipt: ManagedCatalogApplyReceipt,
        command_ref: str,
        request_sha256: str,
        disposition: ManagedCatalogReconfigurationDisposition,
    ) -> StandardControlManagedCatalogReconfigureResponse:
        host = self._current_host
        if host is None:
            raise ReconfigurationCoordinatorError(
                "completed reconfiguration has no production host"
            )
        runtime = host.runtime_publication_identity()
        current = self._catalog_authority.load_snapshot()
        if current != catalog or runtime[:2] != (
            current.catalog_revision,
            current.catalog_sha256,
        ):
            raise ReconfigurationCoordinatorError(
                "completed reconfiguration publication identity drifted"
            )
        return StandardControlManagedCatalogReconfigureResponse(
            disposition=disposition,
            expected_catalog_revision=request.expected_catalog_revision,
            catalog=current,
            reconfiguration_ref=self._reconfiguration_ref(
                command_ref=command_ref,
                request_sha256=request_sha256,
                receipt=receipt,
            ),
            receipt=receipt,
            runtime_catalog_revision=runtime[0],
            runtime_catalog_sha256=runtime[1],
            runtime_registry_sha256=runtime[2],
        )

    def _failed_rebuild(
        self,
        *,
        request: StandardControlManagedCatalogReconfigureRequest,
        catalog: ManagedCatalogSnapshot,
        receipt: ManagedCatalogApplyReceipt,
        command_ref: str,
        request_sha256: str,
        error: StandardPortError,
    ) -> StandardControlManagedCatalogReconfigureResponse:
        return StandardControlManagedCatalogReconfigureResponse(
            disposition=ManagedCatalogReconfigurationDisposition.REBUILD_FAILED,
            expected_catalog_revision=request.expected_catalog_revision,
            catalog=catalog,
            reconfiguration_ref=self._reconfiguration_ref(
                command_ref=command_ref,
                request_sha256=request_sha256,
                receipt=receipt,
            ),
            receipt=receipt,
            error=error,
        )

    @staticmethod
    def _rejected_reconfiguration(
        *,
        request: StandardControlManagedCatalogReconfigureRequest,
        catalog: ManagedCatalogSnapshot,
        error: StandardPortError,
    ) -> StandardControlManagedCatalogReconfigureResponse:
        return StandardControlManagedCatalogReconfigureResponse(
            disposition=ManagedCatalogReconfigurationDisposition.REJECTED,
            expected_catalog_revision=request.expected_catalog_revision,
            catalog=catalog,
            error=error,
        )

    def _retirement_failure_is_retryable(self) -> bool:
        host = self._current_host
        return bool(
            host is None
            or host.phase is not ProductionHostPhase.FAILED
            or host.terminal_zero_active
        )

    @staticmethod
    def _catalog_public_error(error: ManagedCatalogError) -> StandardPortError:
        if isinstance(error, ManagedCatalogRevisionConflict):
            return WorkbenchV2ReconfigurationCoordinator._public_error(
                "managed_catalog_revision_conflict",
                "The managed catalog revision changed before this command.",
                retryable=True,
            )
        if isinstance(error, ManagedCatalogIdempotencyConflict):
            return WorkbenchV2ReconfigurationCoordinator._public_error(
                "managed_catalog_idempotency_conflict",
                "The managed catalog command identity is already bound.",
                retryable=False,
            )
        return WorkbenchV2ReconfigurationCoordinator._public_error(
            "managed_catalog_mutation_rejected",
            "The managed catalog mutation was rejected.",
            retryable=False,
        )

    @staticmethod
    def _public_error(
        code: str,
        message: str,
        *,
        retryable: bool,
    ) -> StandardPortError:
        return StandardPortError(
            code=code,
            message=message,
            retryable=retryable,
        )


def prepare_workbench_v2_reconfiguration_coordinator(
    *,
    roots: WorkbenchRoots,
    task_callers: Mapping[str, StandardTaskCallerGrant],
    control_callers: Mapping[str, StandardControlCallerGrant],
    materializer: ManagedRuntimeMaterializer,
    task_port_catalog_entry_refs: Mapping[str, tuple[str, ...]] | None = None,
    clock: Callable[[], int] | None = None,
) -> WorkbenchV2ReconfigurationCoordinator:
    return WorkbenchV2ReconfigurationCoordinator(
        roots=roots,
        task_callers=task_callers,
        control_callers=control_callers,
        materializer=materializer,
        task_port_catalog_entry_refs=task_port_catalog_entry_refs,
        clock=clock,
    )


__all__ = [
    "ReconfigurationCoordinatorError",
    "ReconfigurationCoordinatorPhase",
    "WorkbenchV2CoordinatorPublishedPorts",
    "WorkbenchV2ReconfigurationCoordinator",
    "WorkbenchV2StableControlPort",
    "prepare_workbench_v2_reconfiguration_coordinator",
]
