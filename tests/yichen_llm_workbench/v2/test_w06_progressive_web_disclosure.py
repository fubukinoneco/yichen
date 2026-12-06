from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.composition import (
    CanonicalContextAuthority,
)
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.context import ContextAuthorityError
from core.yichen_llm_workbench.v2.steps import (
    CapabilityDisclosureSnapshot,
    FrozenRouteSnapshot,
    StepToolDisclosureIntent,
)
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from core.yichen_llm_workbench.v2.tools.registry import (
    StepToolDisclosure,
    UnifiedToolRegistry,
    task_port_tool_capability_sha256,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    create_web_tool_descriptors,
)
from core.yichen_llm_workbench.v2.tools.child_coordination import create_child_coordination_descriptor
from tests.yichen_llm_workbench.v2.test_unified_tools import _common_descriptor
from tests.yichen_llm_workbench.v2.test_artifacts import _initialize_execution


NOW = 1_740_000_000_000
EXECUTION_ID = "execution:w06-progressive-disclosure"
STEP_ID = "step:w06-progressive-disclosure"
TASK_PORT_REF = "port:w06-progressive-disclosure"


def test_builtin_tool_names_are_chinese_without_changing_protocol_identity() -> None:
    descriptors = create_web_tool_descriptors(
        production_kernel_managed=True, checked_at_unix_ms=NOW
    )
    assert {item.descriptor_ref: item.display_name for item in descriptors} == {
        WEB_SEARCH_DESCRIPTOR_REF: "联网搜索", WEB_OPEN_DESCRIPTOR_REF: "读取网页",
    }
    child = create_child_coordination_descriptor(checked_at_unix_ms=NOW)
    assert child.display_name == "子任务协调"
    assert "task_execution_id" in child.description
    assert all(item.descriptor_version >= 1 for item in (*descriptors, child))


def _registry_and_route(*, allowed_refs: tuple[str, ...]):
    registry = UnifiedToolRegistry(clock=lambda: NOW)
    common = _common_descriptor()
    registry.register_management_descriptor(common)
    for descriptor in create_web_tool_descriptors(
        production_kernel_managed=True,
        checked_at_unix_ms=NOW,
    ):
        registry.register_management_descriptor(descriptor)
    snapshot = registry.seal_management_registry()
    by_ref = {item.descriptor_ref: item for item in snapshot.descriptors}
    selected = tuple(by_ref[ref] for ref in allowed_refs)
    capability = CapabilityDisclosureSnapshot(
        capability_envelope_sha256=task_port_tool_capability_sha256(
            task_port_ref=TASK_PORT_REF,
            management_registry_sha256=snapshot.registry_sha256,
            descriptors=selected,
        ),
        tool_catalog_sha256=snapshot.registry_sha256,
        allowed_tool_refs=allowed_refs,
        disclosed_tool_refs=(),
        disclosure_revision=1,
    )
    route = FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=1,
        admission_task_settings_sha256="a" * 64,
        model_option_ref="model:w06",
        reasoning_option_ref="reasoning:w06",
        provider_ref="provider:w06",
        private_route_fingerprint="b" * 64,
        credential_generation=0,
        configured_target_context_tokens=32_000,
        capability=capability,
    )
    return registry, common, route


def _controller_authority(*, task_store, registry, route, intent):
    authority = object.__new__(CanonicalContextAuthority)
    authority._task_store = task_store
    authority._tool_registry = registry
    view = SimpleNamespace(
        execution_id=EXECUTION_ID,
        generation=1,
        task_execution=SimpleNamespace(
            task_port_ref=TASK_PORT_REF,
            created_at_unix_ms=NOW,
            updated_at_unix_ms=NOW,
        ),
    )
    policy = SimpleNamespace(
        tool_policy_ref="policy:w06",
        tool_policy_sha256="c" * 64,
    )
    return authority._freeze_tool_authority(
        view=view,
        route=route,
        policy=policy,
        step_id=STEP_ID,
        tool_disclosure_intent=intent,
        disclosed_at_unix_ms=NOW,
    )


def test_controller_discloses_every_task_allowed_tool_on_every_turn(tmp_path) -> None:
    task_store = TaskExecutionStore(tmp_path)
    _initialize_execution(task_store, EXECUTION_ID)
    allowed = tuple(
        sorted(
            (
                _common_descriptor().descriptor_ref,
                WEB_OPEN_DESCRIPTOR_REF,
                WEB_SEARCH_DESCRIPTOR_REF,
            )
        )
    )
    registry, common, route = _registry_and_route(allowed_refs=allowed)

    disclosure = _controller_authority(
        task_store=task_store,
        registry=registry,
        route=route,
        intent=StepToolDisclosureIntent.GENERIC,
    )

    assert route.capability.allowed_tool_refs == allowed
    assert route.capability.disclosed_tool_refs == ()
    assert disclosure.allowed_descriptor_refs == allowed
    assert disclosure.descriptor_refs == allowed
    runtime_disclosure = disclosure.runtime_disclosure
    assert isinstance(runtime_disclosure, StepToolDisclosure)
    assert tuple(
        item.descriptor_ref
        for item in runtime_disclosure.disclosed_descriptors
    ) == allowed
    search = next(
        item for item in runtime_disclosure.disclosed_descriptors
        if item.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF
    )
    for syntax in (
        "site:", " OR ", "-site:", '-"短语"', '"精确短语"',
        "lang:zh,en", "after:", "before:", "YYYY-MM-DD", "128", "Unicode",
    ):
        assert syntax in search.description
    assert "渠道未知先用普通关键词" in search.description
    assert "不保证360" in search.description
    assert "不填写API的count、Key、端点" in search.description


def test_controller_rejects_half_web_pair_and_untyped_disclosure_intent(tmp_path) -> None:
    task_store = TaskExecutionStore(tmp_path)
    _initialize_execution(task_store, EXECUTION_ID)
    common_ref = _common_descriptor().descriptor_ref
    half = tuple(sorted((common_ref, WEB_SEARCH_DESCRIPTOR_REF)))
    registry, _common, route = _registry_and_route(allowed_refs=half)

    with pytest.raises(ContextAuthorityError, match="frozen Task capability"):
        _controller_authority(
            task_store=task_store,
            registry=registry,
            route=route,
            intent=StepToolDisclosureIntent.GENERIC,
        )

    complete = tuple(
        sorted((common_ref, WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF))
    )
    registry, _common, route = _registry_and_route(allowed_refs=complete)
    with pytest.raises(ContextAuthorityError, match="controller-typed"):
        _controller_authority(
            task_store=task_store,
            registry=registry,
            route=route,
            intent="not-a-disclosure-intent",
        )


def test_model_can_select_an_allowed_web_tool_on_the_first_turn(tmp_path) -> None:
    task_store = TaskExecutionStore(tmp_path)
    _initialize_execution(task_store, EXECUTION_ID)
    allowed = tuple(
        sorted(
            (
                _common_descriptor().descriptor_ref,
                WEB_OPEN_DESCRIPTOR_REF,
                WEB_SEARCH_DESCRIPTOR_REF,
            )
        )
    )
    registry, _common, route = _registry_and_route(allowed_refs=allowed)
    frozen = _controller_authority(
        task_store=task_store,
        registry=registry,
        route=route,
        intent=StepToolDisclosureIntent.GENERIC,
    )
    runtime_disclosure = frozen.runtime_disclosure
    assert isinstance(runtime_disclosure, StepToolDisclosure)
    disclosure = StepToolDisclosure.model_validate_json(canonical_json_bytes(runtime_disclosure))
    assert WEB_SEARCH_DESCRIPTOR_REF in disclosure.descriptor_refs
    assert WEB_OPEN_DESCRIPTOR_REF in disclosure.descriptor_refs
