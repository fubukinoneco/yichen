from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

import core.yichen_llm_workbench.v2.reconfiguration as reconfiguration_module
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.v2.managed_runtime import (
    ManagedRuntimeMaterializer,
    ManagedRuntimeVerificationState,
)
from core.yichen_llm_workbench.v2.management_catalog import PutSkillMutation
from core.yichen_llm_workbench.v2.managed_package_declarations import (
    BROWSER_SERVICE_HANDLER_REFS,
    build_browser_service_runtime_registration,
)
from core.yichen_llm_workbench.v2.tools.descriptors import ToolAvailabilityState
from core.yichen_llm_workbench.v2.production_host import (
    ProductionHostError,
    ProductionHostPhase,
)
from core.yichen_llm_workbench.v2.reconfiguration import (
    ReconfigurationCoordinatorError,
    ReconfigurationCoordinatorPhase,
    WorkbenchV2ReconfigurationCoordinator,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_CATALOG_READ_AUTHORITY,
    CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
    CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
    ControlDisclosureClass,
    ControlTaskScope,
    StandardControlCallerGrant,
    StandardControlCatalogResponse,
    StandardControlManagedCatalogGetRequest,
    StandardControlManagedCatalogReconfigureRequest,
    StandardPortAuthorizationError,
    StandardTaskCallerGrant,
)
from core.yichen_llm_workbench.v2.standard_control_port import (
    CONTROL_COMMAND_CATALOG_REVISION,
    CONTROL_COMMAND_DESCRIPTORS,
    HOST_MANAGED_CONTROL_COMMAND_REFS,
)
from core.yichen_llm_workbench.v2.contracts import (
    OwnerRef,
    TaskOriginEnvelope,
    TaskOriginKind,
)


REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
BROWSER_ENTRY_REF = "tool-package.browser.service.v2"


class _NeverCalledBrowserTransport:
    def __init__(self) -> None:
        self.calls: list[str] = []

    def invoke(self, _request, *, control):
        del control
        self.calls.append("invoke")
        raise AssertionError("materialization executed Browser transport")

    def acknowledge_artifacts(self, _ack, *, control):
        del control
        self.calls.append("ack")
        raise AssertionError("materialization acknowledged Browser artifacts")


class _NeverCalledArtifactIngestor:
    def commit_and_readback(self, **_kwargs):
        raise AssertionError("materialization ingested a Browser artifact")


class _FakePort:
    def __init__(self, host: "_FakeHost", name: str) -> None:
        self._host = host
        self.name = name

    @property
    def dormant(self) -> bool:
        return self._host.phase is not ProductionHostPhase.RUNNING

    def call(self, _payload: Any) -> object:
        if self.dormant:
            raise RuntimeError("underlying standard port is dormant")
        if _payload.get("operation") == "llm.control.catalog":
            return StandardControlCatalogResponse(
                catalog_revision=CONTROL_COMMAND_CATALOG_REVISION,
                settings_revision=1,
                commands=CONTROL_COMMAND_DESCRIPTORS,
            )
        return object()


class _FakePublishedPorts:
    def __init__(self, host: "_FakeHost") -> None:
        self._host = host
        self._task = _FakePort(host, "task")
        self._control = _FakePort(host, "control")

    def task_port(self, _name: str) -> _FakePort:
        return self._task

    def control_port(self, _name: str) -> _FakePort:
        return self._control


class _FakeHost:
    def __init__(
        self,
        *,
        index: int,
        catalog_revision: int,
        catalog_sha256: str,
        events: list[tuple[object, ...]],
        fail_start: bool = False,
        clean_start_failure: bool = True,
        fail_stop: bool = False,
        fail_retire: bool = False,
    ) -> None:
        self.index = index
        self.phase = ProductionHostPhase.PREPARED
        self._catalog_revision = catalog_revision
        self._catalog_sha256 = catalog_sha256
        self._events = events
        self._fail_start = fail_start
        self._clean_start_failure = clean_start_failure
        self._fail_stop = fail_stop
        self._fail_retire = fail_retire
        self._terminal_zero = False
        self._published = _FakePublishedPorts(self)

    @property
    def published_ports(self) -> _FakePublishedPorts:
        if self.phase is not ProductionHostPhase.RUNNING:
            raise RuntimeError("fake host ports are not published")
        return self._published

    @property
    def terminal_zero_active(self) -> bool:
        return self._terminal_zero or self.phase is ProductionHostPhase.RETIRED

    def start(self) -> None:
        self._events.append(("start", self.index, self._catalog_revision))
        if self._fail_start:
            self.phase = ProductionHostPhase.FAILED
            self._terminal_zero = self._clean_start_failure
            raise RuntimeError("injected candidate startup failure")
        self.phase = ProductionHostPhase.RUNNING

    def stop(self) -> None:
        self._events.append(("stop", self.index, self._catalog_revision))
        if self._fail_stop:
            raise RuntimeError("injected host stop failure")
        self.phase = ProductionHostPhase.STOPPED

    def retire(self) -> None:
        self._events.append(("retire", self.index, self._catalog_revision))
        if self._fail_retire:
            raise RuntimeError("injected host retirement failure")
        self.phase = ProductionHostPhase.RETIRED
        self._terminal_zero = True

    def runtime_publication_identity(self) -> tuple[int, str, str]:
        if self.phase is not ProductionHostPhase.RUNNING:
            raise RuntimeError("fake host runtime is not published")
        return self._catalog_revision, self._catalog_sha256, "f" * 64


class _FakeHostFactory:
    def __init__(
        self,
        *,
        events: list[tuple[object, ...]],
        fail_start_indices: set[int] = frozenset(),
        unknown_start_indices: set[int] = frozenset(),
        fail_stop_indices: set[int] = frozenset(),
        fail_retire_indices: set[int] = frozenset(),
    ) -> None:
        self.events = events
        self.fail_start_indices = set(fail_start_indices)
        self.unknown_start_indices = set(unknown_start_indices)
        self.fail_stop_indices = set(fail_stop_indices)
        self.fail_retire_indices = set(fail_retire_indices)
        self.coordinator: WorkbenchV2ReconfigurationCoordinator | None = None
        self.hosts: list[_FakeHost] = []
        self.task_refs: list[dict[str, tuple[str, ...]]] = []
        self.bundle_descriptor_refs: list[tuple[str, ...]] = []
        self.browser_transport: _NeverCalledBrowserTransport | None = None

    def __call__(self, **kwargs: object) -> _FakeHost:
        assert self.coordinator is not None
        snapshot = self.coordinator._catalog_authority.load_snapshot()
        assert kwargs["expected_managed_catalog_snapshot"] == snapshot
        index = len(self.hosts)
        self.events.append(("prepare", index, snapshot.catalog_revision))
        self.task_refs.append(
            dict(kwargs["task_port_non_web_tool_refs"])  # type: ignore[arg-type]
        )
        bundle = kwargs["managed_non_web_tools"]
        self.bundle_descriptor_refs.append(
            tuple(item.descriptor_ref for item in bundle.descriptors)  # type: ignore[attr-defined]
        )
        with pytest.raises(ReconfigurationCoordinatorError):
            self.coordinator.published_ports
        host = _FakeHost(
            index=index,
            catalog_revision=snapshot.catalog_revision,
            catalog_sha256=snapshot.catalog_sha256,
            events=self.events,
            fail_start=index in self.fail_start_indices,
            clean_start_failure=index not in self.unknown_start_indices,
            fail_stop=index in self.fail_stop_indices,
            fail_retire=index in self.fail_retire_indices,
        )
        self.hosts.append(host)
        return host


def _origin(owner: OwnerRef, *, caller_ref: str) -> TaskOriginEnvelope:
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=owner,
        caller_ref=caller_ref,
        authenticated=True,
        authentication_context_ref=f"auth:{caller_ref}",
        beichen_consultation_allowed=False,
    )


def _control_grant(
    owner: OwnerRef,
    *,
    caller_ref: str,
    scope: ControlTaskScope,
    authority_refs: tuple[str, ...],
) -> StandardControlCallerGrant:
    return StandardControlCallerGrant(
        owner=owner,
        caller_ref=caller_ref,
        authentication_context_ref=f"auth:{caller_ref}",
        authenticated=True,
        disclosure_class=(
            ControlDisclosureClass.BEICHEN_FULL_CONTROL
            if scope is ControlTaskScope.WORKBENCH_MANAGEMENT
            else ControlDisclosureClass.WORKBENCH_OWNER
        ),
        task_scope=scope,
        authority_refs=authority_refs,
    )


def _build_coordinator(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    factory: _FakeHostFactory,
    include_limited_callers: bool = False,
) -> WorkbenchV2ReconfigurationCoordinator:
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "data"),
        str(REPOSITORY_ROOT),
    )
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="w07-test-owner")
    task_grant = StandardTaskCallerGrant(
        origin=_origin(owner, caller_ref="caller:w07-task"),
        allowed_task_port_refs=("port:w07-task",),
    )
    full_authorities = (
        CONTROL_CATALOG_READ_AUTHORITY,
        CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
        CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
    )
    controls: dict[str, StandardControlCallerGrant] = {
        "management": _control_grant(
            owner,
            caller_ref="caller:w07-management",
            scope=ControlTaskScope.WORKBENCH_MANAGEMENT,
            authority_refs=full_authorities,
        )
    }
    if include_limited_callers:
        controls.update(
            {
                "owner": _control_grant(
                    owner,
                    caller_ref="caller:w07-owner",
                    scope=ControlTaskScope.OWNER,
                    authority_refs=full_authorities,
                ),
                "read-only": _control_grant(
                    owner,
                    caller_ref="caller:w07-read-only",
                    scope=ControlTaskScope.WORKBENCH_MANAGEMENT,
                    authority_refs=(CONTROL_MANAGED_CATALOG_READ_AUTHORITY,),
                ),
            }
        )
    monkeypatch.setattr(
        reconfiguration_module,
        "prepare_workbench_v2_production_host",
        factory,
    )
    browser_transport = _NeverCalledBrowserTransport()
    factory.browser_transport = browser_transport
    browser_registration = build_browser_service_runtime_registration(
        REPOSITORY_ROOT,
        transport=browser_transport,
        artifact_ingestor=_NeverCalledArtifactIngestor(),
    )
    coordinator = WorkbenchV2ReconfigurationCoordinator(
        roots=roots,
        task_callers={"task": task_grant},
        control_callers=controls,
        materializer=ManagedRuntimeMaterializer(
            tool_package_registrations=(browser_registration,),
        ),
        task_port_catalog_entry_refs={"port:w07-task": ()},
        clock=lambda: 1_777_300_000_000,
    )
    factory.coordinator = coordinator
    return coordinator


def _skill_request(
    coordinator: WorkbenchV2ReconfigurationCoordinator,
    *,
    key: str = "w07-skill-1",
) -> dict[str, object]:
    catalog = coordinator._catalog_authority.load_snapshot()
    mutation = PutSkillMutation(
        entry_ref="skill.w07.reconfigure",
        desired_enabled=True,
        skill_ref="skill.w07.reconfigure",
        display_name="W07 reconfiguration test skill",
        description="A managed Skill used to verify durable replacement.",
        content_utf8="# W07\n\nUse the standard managed catalog.\n",
    )
    request = StandardControlManagedCatalogReconfigureRequest(
        schema_version="2.0",
        operation="llm.control.managed-catalog.reconfigure",
        caller_idempotency_key=key,
        expected_catalog_revision=catalog.catalog_revision,
        mutation=mutation,
    )
    return request.model_dump(mode="json")


def _get_request() -> dict[str, object]:
    return StandardControlManagedCatalogGetRequest(
        schema_version="2.0",
        operation="llm.control.managed-catalog.get",
    ).model_dump(mode="json")


def _install_apply_spy(
    coordinator: WorkbenchV2ReconfigurationCoordinator,
    events: list[tuple[object, ...]],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    authority = coordinator._catalog_authority
    original = authority.apply_mutation

    def apply(*args: object, **kwargs: object):
        events.append(("catalog-cas", kwargs["expected_revision"]))
        return original(*args, **kwargs)

    monkeypatch.setattr(authority, "apply_mutation", apply)


def test_initial_browser_seed_uses_root_zero_then_starts_exact_catalog_once(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    events: list[tuple[object, ...]] = []
    factory = _FakeHostFactory(events=events)
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)
    _install_apply_spy(coordinator, events, monkeypatch)

    ports = coordinator.start()
    events.append(("publish",))

    assert events == [
        ("catalog-cas", 1),
        ("prepare", 0, 2),
        ("start", 0, 2),
        ("publish",),
    ]
    assert coordinator.phase is ReconfigurationCoordinatorPhase.RUNNING
    assert ports.startup_state == "handoff_complete"
    assert factory.task_refs == [{"port:w07-task": ()}]
    assert len(factory.bundle_descriptor_refs[0]) == 16
    entry = next(
        item
        for item in coordinator._catalog_authority.load_snapshot().entries
        if item.entry_ref == BROWSER_ENTRY_REF
    )
    assert entry.desired_enabled is True
    assert tuple(item.handler_ref for item in entry.profile_bindings) == (
        BROWSER_SERVICE_HANDLER_REFS
    )
    assert all(item.binding_kind == "attempt_profile" for item in entry.profile_bindings)
    assert all(
        item.profile_ref is not None and item.profile_sha256 is not None
        for item in entry.profile_bindings
    )
    assert coordinator._current_materialization is not None
    runtime_entry = next(
        item
        for item in coordinator._current_materialization.snapshot.entries
        if item.entry_ref == BROWSER_ENTRY_REF
    )
    assert runtime_entry.runtime_state is ToolAvailabilityState.AVAILABLE
    assert (
        runtime_entry.verification_state
        is ManagedRuntimeVerificationState.VERIFIED
    )
    assert len(runtime_entry.descriptor_refs) == 16
    assert factory.browser_transport is not None
    assert factory.browser_transport.calls == []
    assert coordinator.published_ports is ports
    management = ports.control_port("management").call(_get_request())
    assert management.catalog == coordinator._catalog_authority.load_snapshot()
    assert management.effective_runtime is not None
    assert management.runtime_registry_sha256 == "f" * 64
    projected_browser = next(
        item
        for item in management.effective_runtime.entries
        if item.entry_ref == BROWSER_ENTRY_REF
    )
    assert projected_browser.runtime_state is ToolAvailabilityState.AVAILABLE
    assert (
        projected_browser.verification_state
        is ManagedRuntimeVerificationState.VERIFIED
    )


def test_browser_declaration_is_preflighted_before_any_host_starts(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    factory = _FakeHostFactory(events=[])
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)

    def reject_declaration(_root):
        raise ValueError("synthetic declaration drift")

    monkeypatch.setattr(
        reconfiguration_module,
        "browser_service_managed_package_declaration",
        reject_declaration,
    )

    with pytest.raises(ValueError, match="declaration drift"):
        coordinator.start()

    assert factory.hosts == []
    assert coordinator.phase is ReconfigurationCoordinatorPhase.DEGRADED
    with pytest.raises(ReconfigurationCoordinatorError, match="not published"):
        _ = coordinator.published_ports


def test_second_same_root_coordinator_cannot_publish_or_mutate_catalog(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first_factory = _FakeHostFactory(events=[])
    first = _build_coordinator(tmp_path, monkeypatch, factory=first_factory)
    first.start()
    catalog_before = first._catalog_authority.catalog_path.read_bytes()

    second_factory = _FakeHostFactory(events=[])
    with pytest.raises(
        ProductionHostError,
        match="already owned or unavailable",
    ):
        _build_coordinator(tmp_path, monkeypatch, factory=second_factory)

    assert first._catalog_authority.catalog_path.read_bytes() == catalog_before
    assert second_factory.hosts == []
    first.close()


def test_reconfigure_requires_management_scope_and_write_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    factory = _FakeHostFactory(events=[])
    coordinator = _build_coordinator(
        tmp_path,
        monkeypatch,
        factory=factory,
        include_limited_callers=True,
    )
    coordinator.start()
    payload = _skill_request(coordinator)

    owner_port = coordinator.published_ports.control_port("owner")
    with pytest.raises(StandardPortAuthorizationError) as owner_error:
        owner_port.call(payload)
    assert owner_error.value.error.code == "standard_port_unauthorized"

    read_only_port = coordinator.published_ports.control_port("read-only")
    with pytest.raises(StandardPortAuthorizationError) as write_error:
        read_only_port.call(payload)
    assert write_error.value.error.code == "standard_port_unauthorized"


def test_host_command_catalog_availability_requires_the_management_surface(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    coordinator = _build_coordinator(
        tmp_path,
        monkeypatch,
        factory=_FakeHostFactory(events=[]),
        include_limited_callers=True,
    )
    ports = coordinator.start()
    try:
        for name, expected in (("management", True), ("owner", False)):
            response = ports.control_port(name).call(
                {"schema_version": "2.0", "operation": "llm.control.catalog"}
            )
            commands = {item.command_ref: item for item in response.commands}
            assert set(commands) == {
                "llm.control.catalog",
                "llm.control.snapshot",
                "llm.control.apply",
                "llm.control.task.cancel",
                "llm.control.task.fuse",
                "llm.control.diagnostics",
                "llm.control.diagnostics.capture",
                "llm.control.managed-catalog.get",
                "llm.control.managed-catalog.reconfigure",
            }
            assert all(
                commands[ref].available is expected
                for ref in HOST_MANAGED_CONTROL_COMMAND_REFS
            )
            assert all(
                item.available
                for ref, item in commands.items()
                if ref not in HOST_MANAGED_CONTROL_COMMAND_REFS
            )
    finally:
        coordinator.close()


def test_clean_rebuild_failure_keeps_stable_get_and_replays_receipt_on_retry(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    events: list[tuple[object, ...]] = []
    factory = _FakeHostFactory(events=events, fail_start_indices={1})
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)
    coordinator.start()
    stable_ports = coordinator.published_ports
    stable_control = stable_ports.control_port("management")
    old_task_port = stable_ports.task_port("task")
    payload = _skill_request(coordinator)
    events = factory.events
    _install_apply_spy(coordinator, events, monkeypatch)

    failed = stable_control.call(payload)
    assert failed.disposition.value == "rebuild-failed"
    assert failed.receipt is not None
    assert failed.runtime_catalog_revision is None
    assert failed.error is not None
    assert failed.error.code == "managed_runtime_rebuild_failed"
    assert coordinator.phase is ReconfigurationCoordinatorPhase.DEGRADED
    assert coordinator.published_ports is stable_ports
    got = stable_control.call(_get_request())
    assert got.catalog == failed.catalog
    assert got.effective_runtime is None
    assert got.runtime_registry_sha256 is None
    assert old_task_port.dormant
    assert events.count(("catalog-cas", 2)) == 1
    assert len(factory.hosts) == 2

    retried = stable_control.call(payload)
    assert retried.disposition.value == "replayed"
    assert retried.receipt == failed.receipt
    assert retried.runtime_catalog_revision == retried.catalog.catalog_revision
    assert retried.runtime_catalog_sha256 == retried.catalog.catalog_sha256
    recovered = stable_control.call(_get_request())
    assert recovered.effective_runtime is not None
    assert recovered.runtime_registry_sha256 == "f" * 64
    assert coordinator.phase is ReconfigurationCoordinatorPhase.RUNNING
    assert coordinator.published_ports is stable_ports
    assert len(factory.hosts) == 3
    assert old_task_port.dormant
    assert stable_ports.task_port("task") is not old_task_port
    assert events.count(("catalog-cas", 2)) == 1


def test_unknown_failed_candidate_is_retained_and_retry_does_not_start_second_host(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    factory = _FakeHostFactory(
        events=[],
        fail_start_indices={1},
        unknown_start_indices={1},
    )
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)
    coordinator.start()
    stable_control = coordinator.published_ports.control_port("management")
    payload = _skill_request(coordinator)

    failed = stable_control.call(payload)
    assert failed.disposition.value == "rebuild-failed"
    assert failed.error is not None
    assert failed.error.code == "managed_runtime_rebuild_failed"
    assert coordinator.phase is ReconfigurationCoordinatorPhase.DEGRADED
    assert len(factory.hosts) == 2
    assert factory.hosts[-1].phase is ProductionHostPhase.FAILED
    assert not factory.hosts[-1].terminal_zero_active

    retry = stable_control.call(payload)
    assert retry.disposition.value == "rebuild-failed"
    assert retry.error is not None
    assert retry.error.code == "zero_active_retirement_failed"
    assert len(factory.hosts) == 2


def test_reconfiguration_retries_the_same_stopping_host_before_catalog_commit(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    factory = _FakeHostFactory(events=[])
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)
    coordinator.start()
    host = factory.hosts[0]
    original_stop = host.stop
    stop_calls = 0

    def stop_once_pending() -> None:
        nonlocal stop_calls
        stop_calls += 1
        if stop_calls == 1:
            host.phase = ProductionHostPhase.STOPPING
            raise RuntimeError("injected retryable stop preflight")
        original_stop()

    monkeypatch.setattr(host, "stop", stop_once_pending)
    port = coordinator.published_ports.control_port("management")
    payload = _skill_request(coordinator)
    catalog_before = coordinator._catalog_authority.load_snapshot()

    rejected = port.call(payload)
    assert rejected.disposition.value == "rejected"
    assert rejected.error is not None and rejected.error.retryable
    assert host.phase is ProductionHostPhase.STOPPING
    assert coordinator._catalog_authority.load_snapshot() == catalog_before
    assert len(factory.hosts) == 1

    applied = port.call(payload)
    assert applied.disposition.value == "applied"
    assert stop_calls == 2
    assert host.phase is ProductionHostPhase.RETIRED
    assert len(factory.hosts) == 2
    coordinator.close()


def test_failed_candidate_cleanup_retries_its_stopping_host() -> None:
    events: list[tuple[object, ...]] = []
    host = _FakeHost(
        index=0,
        catalog_revision=1,
        catalog_sha256="a" * 64,
        events=events,
    )
    host.phase = ProductionHostPhase.STOPPING

    assert WorkbenchV2ReconfigurationCoordinator._dispose_candidate(
        host,
        primary=RuntimeError("injected startup publication failure"),
    )
    assert host.phase is ProductionHostPhase.RETIRED
    assert events == [("stop", 0, 1), ("retire", 0, 1)]


@pytest.mark.parametrize("failure", ("stop", "retire"))
def test_retirement_failure_does_not_change_catalog_bytes_or_revision(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    failure: str,
) -> None:
    events: list[tuple[object, ...]] = []
    factory = _FakeHostFactory(
        events=events,
        fail_stop_indices={0} if failure == "stop" else set(),
        fail_retire_indices={0} if failure == "retire" else set(),
    )
    coordinator = _build_coordinator(tmp_path, monkeypatch, factory=factory)
    coordinator.start()
    stable_control = coordinator.published_ports.control_port("management")
    catalog_before = coordinator._catalog_authority.load_snapshot()
    bytes_before = coordinator._catalog_authority.catalog_path.read_bytes()

    response = stable_control.call(_skill_request(coordinator))

    assert response.disposition.value == "rejected"
    assert response.error is not None
    assert response.error.code == "zero_active_retirement_failed"
    assert response.catalog == catalog_before
    assert coordinator._catalog_authority.load_snapshot() == catalog_before
    assert coordinator._catalog_authority.catalog_path.read_bytes() == bytes_before
    assert not any(item[0] == "catalog-cas" for item in events)
    assert coordinator.phase is ReconfigurationCoordinatorPhase.DEGRADED
