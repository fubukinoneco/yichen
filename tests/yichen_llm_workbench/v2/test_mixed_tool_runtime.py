from __future__ import annotations

from pathlib import Path
from types import MappingProxyType

import pytest

import tests.yichen_llm_workbench.v2.test_kernel as kernel_tests
import core.yichen_llm_workbench.v2.kernel as kernel_module
from core.yichen_llm_workbench.v2.kernel import (
    KernelConflictError,
    KernelDormantError,
    create_workbench_v2_production_kernel,
)
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    ToolAttemptReservationProfile,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import (
    ToolPackageDescriptorAdapter,
    ToolPackageExecutionBackend,
)
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.registry import TaskToolEnvelopeRequest
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    register_web_production_management_components,
)
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    _manifest,
    _package_binding,
)


class _DormantV2Host:
    def query_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("catalog composition must not query the package host")

    def execute_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("catalog composition must not execute the package host")

    def reconcile_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("catalog composition must not reconcile the package host")


class _StrictPackageAuthority:
    def __init__(self, *, descriptor, backend, authority_ref: str | None = None):
        self.authority_ref = authority_ref or descriptor.origin.execution_authority_ref
        self._descriptor = descriptor
        self._backend = backend

    def verify_backend_identity(self, *, descriptor, backend) -> bool:
        return descriptor == self._descriptor and backend is self._backend


def _package_attempt_profile(descriptor) -> ToolAttemptReservationProfile:
    return ToolAttemptReservationProfile.create(
        profile_ref=f"budget-profile:{descriptor.descriptor_ref}.test.v1",
        descriptor_ref=descriptor.descriptor_ref,
        descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref,
        rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref,
        timeout_ms=descriptor.timeout_ms,
        reservation=BudgetLimitVector.from_overrides(
            wall_time_ms=descriptor.timeout_ms,
            active_time_ms=descriptor.timeout_ms,
            tool_cost_units=1,
            artifact_bytes=64 * 1024,
            step_working_set_bytes=64 * 1024,
        ),
    )


def _graph_with_package(
    monkeypatch: pytest.MonkeyPatch,
    data_root: Path,
    config_root: Path,
    *,
    with_web: bool,
):
    descriptor = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(),
    )[0]

    def register(*, tool_registry, projector_registry, checked_at_unix_ms):
        result = register_web_production_management_components(
            tool_registry=tool_registry,
            projector_registry=projector_registry,
            checked_at_unix_ms=checked_at_unix_ms,
        )
        tool_registry.register_management_descriptor(descriptor)
        return result

    monkeypatch.setattr(
        kernel_tests,
        "register_web_production_management_components",
        register,
    )
    graph = kernel_tests._graph(
        data_root,
        config_root,
        child_capabilities=tuple(
            sorted(
                (
                    descriptor.descriptor_ref,
                    *((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF) if with_web else ()),
                )
            )
        ),
        additional_tool_attempt_profiles=(_package_attempt_profile(descriptor),),
    )
    backend = ToolPackageExecutionBackend(
        descriptor=descriptor,
        host=_DormantV2Host(),
    )
    return graph, descriptor, backend


def _issue(graph, *, descriptor, backend):
    authority = _StrictPackageAuthority(descriptor=descriptor, backend=backend)
    application = create_workbench_v2_production_kernel(
        composition=graph.composition,
        effect_queue=graph.queue,
        provider_runtime_plan=graph.runtime_plan,
        provider_routes=(graph.registration,),
        control_plane_plan=graph.control_plane_plan,
        web_runtime_plan=graph.web_runtime_plan,
        tool_backends={descriptor.descriptor_ref: backend},
        tool_backend_identity_authorities={authority.authority_ref: authority},
    )
    graph.kernel = application
    return application


def _envelope(graph, descriptor_refs: tuple[str, ...]):
    snapshot = graph.composition.tool_registry.management_snapshot
    selected = tuple(
        item for item in snapshot.descriptors if item.descriptor_ref in descriptor_refs
    )
    return graph.composition.tool_registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=graph.execution_id,
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=tuple(sorted(descriptor_refs)),
            allowed_capability_refs=tuple(
                sorted(
                    {
                        ref
                        for descriptor in selected
                        for ref in descriptor.required_capability_refs
                    }
                )
            ),
            allowed_permission_refs=tuple(
                sorted(
                    {
                        ref
                        for descriptor in selected
                        for ref in descriptor.security.permission_refs
                    }
                )
            ),
            policy_ref="policy:task-tools",
            frozen_at_unix_ms=kernel_tests.NOW,
        )
    )


def _event_types(graph) -> tuple[str, ...]:
    return tuple(
        event.event_type
        for transaction in graph.composition.task_store.read_transactions(
            graph.execution_id
        )
        for event in transaction.events
    )


def test_package_only_gateway_does_not_start_web(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, descriptor, backend = _graph_with_package(
        monkeypatch,
        tmp_path / "package-data",
        tmp_path / "package-config",
        with_web=False,
    )
    # The route fixture is irrelevant to this direct composition assertion; the
    # durable envelope remains the only executable catalog.
    application = _issue(
        graph,
        descriptor=descriptor,
        backend=backend,
    )
    try:
        application.compose_tool_runtime(
            execution_id=graph.execution_id,
            envelope=_envelope(graph, (descriptor.descriptor_ref,)),
        )
        assert "b12.web_runtime.managed_plan.v1" not in _event_types(graph)
    finally:
        graph.close()


def test_published_gateway_reuses_its_once_accepted_catalog(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, descriptor, backend = _graph_with_package(
        monkeypatch,
        tmp_path / "indexed-data",
        tmp_path / "indexed-config",
        with_web=False,
    )
    captured = []
    original_init = kernel_module.WorkbenchV2ProductionKernel.__init__

    def capture(kernel, *args, **kwargs):
        original_init(kernel, *args, **kwargs)
        captured.append(kernel)

    monkeypatch.setattr(
        kernel_module.WorkbenchV2ProductionKernel,
        "__init__",
        capture,
    )
    application = _issue(graph, descriptor=descriptor, backend=backend)
    [kernel] = captured
    selection_calls = 0
    original_selection = (
        kernel_module.WorkbenchV2ProductionKernel._managed_non_web_selection
    )

    def selected(owner, descriptor_refs):
        nonlocal selection_calls
        selection_calls += 1
        return original_selection(owner, descriptor_refs)

    monkeypatch.setattr(
        kernel_module.WorkbenchV2ProductionKernel,
        "_managed_non_web_selection",
        selected,
    )
    try:
        application.compose_tool_runtime(
            execution_id=graph.execution_id,
            envelope=_envelope(graph, (descriptor.descriptor_ref,)),
        )
        gateway = kernel.tool_gateway(graph.execution_id)
        for _ in range(8):
            assert kernel.tool_gateway(graph.execution_id) is gateway
        assert selection_calls == 1

        accepted_backends = gateway._backends
        gateway._backends = MappingProxyType(dict(accepted_backends))
        with pytest.raises(KernelDormantError, match="catalog"):
            kernel.tool_gateway(graph.execution_id)
        gateway._backends = accepted_backends
        assert kernel.tool_gateway(graph.execution_id) is gateway
    finally:
        graph.close()


def test_mixed_gateway_reuses_web_pair_and_one_package_backend(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, descriptor, backend = _graph_with_package(
        monkeypatch,
        tmp_path / "mixed-data",
        tmp_path / "mixed-config",
        with_web=True,
    )
    application = _issue(
        graph,
        descriptor=descriptor,
        backend=backend,
    )
    try:
        application.compose_tool_runtime(
            execution_id=graph.execution_id,
            envelope=_envelope(
                graph,
                tuple(
                    sorted(
                        (
                            WEB_OPEN_DESCRIPTOR_REF,
                            WEB_SEARCH_DESCRIPTOR_REF,
                            descriptor.descriptor_ref,
                        )
                    )
                ),
            ),
        )
        assert _event_types(graph).count("b12.web_runtime.managed_plan.v1") == 1
    finally:
        graph.close()


def test_kernel_rejects_missing_backend_for_runnable_catalog_descriptor(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, _descriptor, _backend = _graph_with_package(
        monkeypatch,
        tmp_path / "missing-data",
        tmp_path / "missing-config",
        with_web=False,
    )
    with pytest.raises(KernelConflictError):
        create_workbench_v2_production_kernel(
            composition=graph.composition,
            effect_queue=graph.queue,
            provider_runtime_plan=graph.runtime_plan,
            provider_routes=(graph.registration,),
            control_plane_plan=graph.control_plane_plan,
            web_runtime_plan=graph.web_runtime_plan,
        )


def test_kernel_rejects_missing_wrong_or_backend_mismatched_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, descriptor, backend = _graph_with_package(
        monkeypatch,
        tmp_path / "authority-data",
        tmp_path / "authority-config",
        with_web=False,
    )
    arguments = {
        "composition": graph.composition,
        "effect_queue": graph.queue,
        "provider_runtime_plan": graph.runtime_plan,
        "provider_routes": (graph.registration,),
        "control_plane_plan": graph.control_plane_plan,
        "web_runtime_plan": graph.web_runtime_plan,
        "tool_backends": {descriptor.descriptor_ref: backend},
    }
    authority_ref = descriptor.origin.execution_authority_ref

    with pytest.raises(KernelConflictError):
        create_workbench_v2_production_kernel(**arguments)

    wrong = _StrictPackageAuthority(
        descriptor=descriptor,
        backend=backend,
        authority_ref="host:wrong-package-authority",
    )
    with pytest.raises(KernelConflictError):
        create_workbench_v2_production_kernel(
            **arguments,
            tool_backend_identity_authorities={authority_ref: wrong},
        )

    replacement = ToolPackageExecutionBackend(
        descriptor=descriptor,
        host=_DormantV2Host(),
    )
    strict = _StrictPackageAuthority(
        descriptor=descriptor,
        backend=backend,
    )
    with pytest.raises(KernelConflictError):
        create_workbench_v2_production_kernel(
            **{
                **arguments,
                "tool_backends": {descriptor.descriptor_ref: replacement},
            },
            tool_backend_identity_authorities={authority_ref: strict},
        )
