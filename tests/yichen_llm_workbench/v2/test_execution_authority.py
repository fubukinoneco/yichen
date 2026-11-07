from __future__ import annotations

from types import SimpleNamespace
import hashlib

import pytest

import core.yichen_llm_workbench.v2.kernel as kernel_module
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    BudgetPolicySnapshot,
    StaticBudgetPolicyResolver,
    ToolAttemptReservationProfile,
)
from core.yichen_llm_workbench.v2.composition import (
    ManagementContextPolicyRegistry,
    ManagementRouteRegistry,
)
from core.yichen_llm_workbench.v2.contracts import (
    ArtifactRef,
    StepToolDisclosureIntent,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.planning import B05CorruptionError
from core.yichen_llm_workbench.v2.steps import (
    CursorKind,
    FrozenStepToolAuthority,
    StepCursorEventData,
    StepExecutionCursor,
)
from core.yichen_llm_workbench.v2.tool_runtime import KernelTaskToolExecutionPort
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    B06ToolBudgetAuthority,
)
from core.yichen_llm_workbench.v2.tools.registry import (
    TaskToolEnvelopeRequest,
    UnifiedToolRegistry,
    controller_step_disclosure_refs,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import (
    ToolGatewayInvocation,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    ToolGatewayDormantError,
    create_web_tool_descriptors,
)
from tests.yichen_llm_workbench.v2.test_kernel import _graph
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    NOW,
    _common_descriptor,
    _effect_receipt,
    _owner,
)


def _invocation(execution_id: str, descriptor_ref: str) -> ToolGatewayInvocation:
    return ToolGatewayInvocation.create(
        execution_id=execution_id,
        owner=_owner(execution_id),
        generation=1,
        step_id="step:authority",
        plan_item_id="plan-item:authority",
        plan_revision_id="plan-revision:authority",
        attempt_ref=f"attempt:{execution_id}",
        call_ref=f"call:{execution_id}",
        descriptor_ref=descriptor_ref,
        task_envelope_sha256="1" * 64,
        step_disclosure_sha256="2" * 64,
        arguments={},
        idempotency_key=f"idempotency:{execution_id}",
        effect_intent_ref=f"effect:{execution_id}",
        effect_intent_sha256="3" * 64,
        effect_authorization_payload_sha256="4" * 64,
        requested_at_unix_ms=NOW,
    )


def test_b06_tool_budget_resolves_the_invocation_execution_limit() -> None:
    descriptor = _common_descriptor()
    limits = {
        "task:revision-1": BudgetLimitVector.from_overrides(
            artifact_bytes=11,
            wall_time_ms=descriptor.timeout_ms,
            active_time_ms=descriptor.timeout_ms,
            tool_cost_units=1,
        ),
        "task:revision-2": BudgetLimitVector.from_overrides(
            artifact_bytes=22,
            wall_time_ms=descriptor.timeout_ms,
            active_time_ms=descriptor.timeout_ms,
            tool_cost_units=2,
        ),
    }
    policies = {}
    for index, (execution_id, reservation) in enumerate(limits.items(), start=1):
        profile = ToolAttemptReservationProfile.create(
            profile_ref=f"budget-profile:{descriptor.descriptor_ref}:{index}",
            descriptor_ref=descriptor.descriptor_ref,
            descriptor_sha256=descriptor.descriptor_sha256,
            cost_class_ref=descriptor.cost_class_ref,
            rate_scope_ref=descriptor.rate_scope_ref,
            retry_policy_ref=descriptor.retry_policy_ref,
            timeout_ms=descriptor.timeout_ms,
            reservation=reservation,
        )
        hard = BudgetLimitVector.from_overrides(
            artifact_bytes=100,
            wall_time_ms=descriptor.timeout_ms * 4,
            active_time_ms=descriptor.timeout_ms * 4,
            tool_cost_units=100,
        )
        policies[execution_id] = BudgetPolicySnapshot.create(
            policy_ref=f"policy:test:{index}",
            settings_revision=index,
            admission_task_settings_sha256=f"{index}" * 64,
            hard_limits=hard,
            initial_soft_tranche=hard,
            maximum_step_attempt_reservation=hard,
            maximum_continuation_tranche=hard,
            closure_tranche=hard,
            minimum_marginal_value_bps=0,
            soft_warning_remaining_bps=0,
            fuse_on_unknown_dimensions=(),
            management_tool_registry_sha256="7" * 64,
            tool_attempt_profiles=(profile,),
        )
    reservations = []

    class Governor:
        def reserve_attempt(self, request):
            reservations.append(request)
            return SimpleNamespace(
                reservation_id=f"reservation:{request.binding.execution_id}",
                reservation_sha256="5" * 64,
            )

    def read_view(execution_id: str):
        return SimpleNamespace(
            execution_id=execution_id,
            generation=1,
            head_sequence=1,
            head_transaction_sha256="6" * 64,
            current_session=SimpleNamespace(lease_id=f"lease:{execution_id}"),
            main_agent=SimpleNamespace(identity=_owner(execution_id).identity),
        )

    resolved = []

    def resolve_limit(execution_id: str, selected_descriptor):
        resolved.append((execution_id, selected_descriptor))
        policy = policies[execution_id]
        profile = policy.tool_attempt_profile(selected_descriptor.descriptor_ref)
        assert profile is not None
        return policy, profile

    authority = B06ToolBudgetAuthority(
        governor=Governor(),
        view_reader=read_view,
        limit_resolver=resolve_limit,
        clock=lambda: NOW,
    )
    for execution_id in limits:
        authority.reserve(
            invocation=_invocation(execution_id, descriptor.descriptor_ref),
            descriptor=descriptor,
            effect_receipt=_effect_receipt(
                attempt_ref=f"attempt:{execution_id}",
                authorization_sha256="4" * 64,
                execution_id=execution_id,
            ),
        )

    assert resolved == [
        (execution_id, descriptor) for execution_id in limits
    ]
    assert [item.requested for item in reservations] == list(limits.values())


def _durable_tool_authority_fixture(
    *,
    include_web: bool = False,
    task_store: object | None = None,
):
    registry = UnifiedToolRegistry(clock=lambda: NOW)
    descriptor = _common_descriptor()
    descriptors = [descriptor]
    if include_web:
        descriptors.extend(
            create_web_tool_descriptors(
                production_kernel_managed=True,
                checked_at_unix_ms=NOW,
            )
        )
    for item in descriptors:
        registry.register_management_descriptor(item)
    snapshot = registry.seal_management_registry()
    execution_id = "task:durable-authority"
    step_id = "step:durable-authority"
    generation = 1
    policy_sha256 = "7" * 64
    policy = SimpleNamespace(
        tool_policy_ref="policy:task-materialization",
        tool_policy_sha256=policy_sha256,
    )
    allowed_refs = tuple(sorted(item.descriptor_ref for item in descriptors))
    allowed_capability_refs = tuple(
        sorted(
            {
                capability
                for item in descriptors
                for capability in item.required_capability_refs
            }
        )
    )
    allowed_permission_refs = tuple(
        sorted(
            {
                permission
                for item in descriptors
                for permission in item.security.permission_refs
            }
        )
    )
    route = SimpleNamespace(
        capability=SimpleNamespace(
            allowed_tool_refs=allowed_refs,
            disclosed_tool_refs=(),
        )
    )
    envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=execution_id,
            generation=generation,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=allowed_refs,
            allowed_capability_refs=allowed_capability_refs,
            allowed_permission_refs=allowed_permission_refs,
            policy_ref=policy.tool_policy_ref,
            frozen_at_unix_ms=NOW,
        )
    )
    disclosed_refs = controller_step_disclosure_refs(
        allowed_descriptor_refs=allowed_refs,
        disclosure_intent=StepToolDisclosureIntent.GENERIC.value,
    )
    receipt_ref = (
        "step-tool-disclosure-"
        + canonical_sha256(
            [
                str(policy_sha256),
                step_id,
                StepToolDisclosureIntent.GENERIC.value,
                str(generation),
            ]
        )[:48]
    )
    disclosure = registry.disclose_step_tools(
        envelope=envelope,
        step_id=step_id,
        descriptor_refs=disclosed_refs,
        policy_receipt_ref=receipt_ref,
        disclosed_at_unix_ms=NOW,
    )
    authority = FrozenStepToolAuthority(
        task_envelope=envelope.model_dump(mode="json"),
        step_disclosure=disclosure.model_dump(mode="json"),
    )
    materialization = SimpleNamespace(
        route=route,
        context_policy=policy,
    )
    composition = SimpleNamespace(
        lifecycle=SimpleNamespace(
            read_lifecycle_view=lambda selected_execution_id: SimpleNamespace(
                execution_id=selected_execution_id,
                generation=generation,
            )
        ),
        resolve_execution_materialization=(
            lambda selected_execution_id: materialization
            if selected_execution_id == execution_id
            else None
        ),
        tool_registry=registry,
    )
    port = KernelTaskToolExecutionPort(
        kernel=SimpleNamespace(
            composition=composition,
            task_store=task_store,
        ),
        execution_id=execution_id,
    )
    prepared = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=authority,
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=route,
        step=SimpleNamespace(step_id=step_id),
    )
    return port, prepared, registry, descriptor, envelope


def test_tool_runtime_reuses_only_a_fully_equal_accepted_authority(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class LiveTaskCache:
        def __init__(self) -> None:
            self.values = {}

        def _cached_live_value(
            self,
            execution_id,
            namespace,
            key,
            builder,
            **_kwargs,
        ):
            cache_key = (execution_id, namespace, key)
            if cache_key not in self.values:
                self.values[cache_key] = builder()
            return self.values[cache_key]

    live_cache = LiveTaskCache()
    port, prepared, _registry, _descriptor, _envelope = (
        _durable_tool_authority_fixture(task_store=live_cache)
    )
    parse_calls = 0
    original = KernelTaskToolExecutionPort._parse_authority

    def counted(authority):
        nonlocal parse_calls
        parse_calls += 1
        return original(authority)

    monkeypatch.setattr(
        KernelTaskToolExecutionPort,
        "_parse_authority",
        staticmethod(counted),
    )
    first = port._authority(prepared)
    assert port._authority(prepared) == first
    assert parse_calls == 1
    assert len(live_cache.values) == 1

    original_authority = prepared.projection_request.tool_authority
    cloned_authority = FrozenStepToolAuthority(
        task_envelope=original_authority.model_dump(mode="json")["task_envelope"],
        step_disclosure=original_authority.model_dump(mode="json")[
            "step_disclosure"
        ],
    )
    cloned_prepared = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=cloned_authority,
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    assert port._authority(cloned_prepared) == first
    assert parse_calls == 1
    assert len(live_cache.values) == 1

    forged_payload = original_authority.model_dump(mode="json")
    forged_payload["task_envelope"]["policy_ref"] = "policy:forged-same-digest"
    forged_prepared = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=FrozenStepToolAuthority.model_construct(
                **forged_payload
            ),
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    with pytest.raises(B05CorruptionError, match="corrupt"):
        port._authority(forged_prepared)
    assert parse_calls == 2

    live_cache.values.clear()
    assert port._authority(cloned_prepared) == first
    assert parse_calls == 3


def test_referenced_step_authority_reuses_task_catalog_without_inline_descriptors(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class LiveTaskCache:
        def __init__(self) -> None:
            self.values = {}
            self.encoded_catalog = None
            self.artifact_reads = 0

        def _cached_live_value(
            self,
            execution_id,
            namespace,
            key,
            builder,
            **_kwargs,
        ):
            cache_key = (execution_id, namespace, key)
            if cache_key not in self.values:
                self.values[cache_key] = builder()
            return self.values[cache_key]

        def read_artifact(self, _execution_id, _artifact):
            assert self.encoded_catalog is not None
            self.artifact_reads += 1
            return self.encoded_catalog

    live_cache = LiveTaskCache()
    port, prepared, registry, descriptor, _envelope = (
        _durable_tool_authority_fixture(task_store=live_cache)
    )
    legacy = prepared.projection_request.tool_authority
    envelope, disclosure = port._parse_authority(legacy)
    encoded = canonical_json_bytes(envelope)
    live_cache.encoded_catalog = encoded
    digest = hashlib.sha256(encoded).hexdigest()
    catalog_artifact = ArtifactRef(
        artifact_ref=f"artifact:{digest}",
        sha256=digest,
        media_type=(
            "application/vnd.yichen.workbench.task-tool-envelope+json"
        ),
        size_bytes=len(encoded),
    )
    referenced = FrozenStepToolAuthority.model_validate_json(
        canonical_json_bytes(
            FrozenStepToolAuthority.from_runtime(
                task_envelope=envelope,
                step_disclosure=disclosure,
                catalog_artifact=catalog_artifact,
            )
        )
    )
    prepared.projection_request.tool_authority = referenced

    def reject_legacy_parse(_authority):
        raise AssertionError("referenced authority used the legacy JSON parser")

    monkeypatch.setattr(
        KernelTaskToolExecutionPort,
        "_parse_authority",
        staticmethod(reject_legacy_parse),
    )
    first = port._authority(prepared)
    assert port._authority(prepared) == first
    assert first[0].descriptors == (descriptor,)
    assert first[1].disclosed_descriptors == (descriptor,)
    durable = referenced.model_dump(mode="json")
    assert durable["schema_version"] == "2.0"
    assert durable["task_envelope"] is None
    assert durable["step_disclosure"] is None
    assert durable["task_catalog_ref"]["descriptor_refs"] == [
        descriptor.descriptor_ref
    ]
    assert len(live_cache.values) == 2
    assert live_cache.artifact_reads == 1

    second_step_id = "step:durable-authority:second"
    second_disclosure = registry.disclose_step_tools(
        envelope=envelope,
        step_id=second_step_id,
        descriptor_refs=disclosure.descriptor_refs,
        policy_receipt_ref=(
            "step-tool-disclosure-"
            + canonical_sha256(
                [
                    "7" * 64,
                    second_step_id,
                    StepToolDisclosureIntent.GENERIC.value,
                    "1",
                ]
            )[:48]
        ),
        disclosed_at_unix_ms=NOW,
    )
    second_authority = FrozenStepToolAuthority.model_validate_json(
        canonical_json_bytes(
            FrozenStepToolAuthority.from_runtime(
                task_envelope=envelope,
                step_disclosure=second_disclosure,
                catalog_artifact=catalog_artifact,
            )
        )
    )
    second = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=second_authority,
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=SimpleNamespace(step_id=second_step_id),
    )
    assert port._authority(second)[0] is first[0]
    assert live_cache.artifact_reads == 1
    assert len(live_cache.values) == 2

    catalog_ref = referenced.task_catalog_ref
    disclosure_ref = referenced.step_disclosure_ref
    assert catalog_ref is not None and disclosure_ref is not None
    cross_generation = FrozenStepToolAuthority(
        schema_version="2.0",
        task_catalog_ref=catalog_ref.model_copy(update={"generation": 2}),
        step_disclosure_ref=disclosure_ref.model_copy(update={"generation": 2}),
    )
    live_cache.values.clear()
    cross_generation_prepared = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=cross_generation,
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    with pytest.raises(B05CorruptionError, match="reference is corrupt"):
        port._authority(cross_generation_prepared)


def test_tool_runtime_requires_the_durable_task_materialization_authority() -> None:
    port, prepared, registry, descriptor, _envelope = (
        _durable_tool_authority_fixture()
    )
    envelope, disclosure = port._authority(prepared)
    assert envelope.descriptor_refs == disclosure.descriptor_refs == (
        descriptor.descriptor_ref,
    )

    missing = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=None,
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    with pytest.raises(B05CorruptionError, match="absent or outside"):
        port._authority(missing)

    snapshot = registry.management_snapshot
    forged_envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=envelope.execution_id,
            generation=envelope.generation,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=envelope.descriptor_refs,
            allowed_capability_refs=envelope.allowed_capability_refs,
            allowed_permission_refs=envelope.allowed_permission_refs,
            policy_ref="policy:forged-startup-fallback",
            frozen_at_unix_ms=NOW,
        )
    )
    forged_disclosure = registry.disclose_step_tools(
        envelope=forged_envelope,
        step_id=prepared.step.step_id,
        descriptor_refs=envelope.descriptor_refs,
        policy_receipt_ref="receipt:forged",
        disclosed_at_unix_ms=NOW,
    )
    forged = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=FrozenStepToolAuthority(
                task_envelope=forged_envelope.model_dump(mode="json"),
                step_disclosure=forged_disclosure.model_dump(mode="json"),
            ),
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    with pytest.raises(B05CorruptionError, match="differs from"):
        port._authority(forged)


def test_tool_runtime_re_fences_frozen_authority_after_recovery_claim() -> None:
    port, prepared, _registry, _descriptor, original_envelope = (
        _durable_tool_authority_fixture()
    )
    recovery_session_id = "session:recovery"
    recovery_cursor = StepExecutionCursor(
        step_id=prepared.step.step_id,
        cursor_revision=2,
        kind=CursorKind.RECOVERY_CLAIM,
        attempt_id="recovery:authority",
        request_sha256="1" * 64,
        frozen_step_sha256="2" * 64,
        outcome_known=False,
        recovery_session_id=recovery_session_id,
        recovery_generation=2,
    )
    port._kernel.composition.lifecycle.read_lifecycle_view = (
        lambda selected_execution_id: SimpleNamespace(
            execution_id=selected_execution_id,
            generation=2,
            current_session=SimpleNamespace(session_id=recovery_session_id),
        )
    )
    port._kernel.composition.b05_codec = SimpleNamespace(
        read_fold=lambda _lifecycle, selected_execution_id: SimpleNamespace(
            execution_id=selected_execution_id,
            decoded_events=(
                SimpleNamespace(body=StepCursorEventData(cursor=recovery_cursor)),
            ),
        )
    )

    rebound_envelope, rebound_disclosure = port._authority(prepared)

    assert original_envelope.generation == 1
    assert rebound_envelope.generation == 2
    assert rebound_disclosure.generation == 2
    assert rebound_envelope.descriptor_refs == original_envelope.descriptor_refs
    assert rebound_disclosure.descriptor_refs == (
        prepared.projection_request.tool_authority.step_disclosure[
            "disclosed_descriptors"
        ][0]["descriptor_ref"],
    )


def test_task_allowlist_and_step_disclosure_are_exact_and_intent_bound() -> None:
    port, prepared, registry, common, _envelope = _durable_tool_authority_fixture(
        include_web=True
    )
    envelope, disclosure = port._authority(prepared)

    assert {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF} <= set(
        envelope.descriptor_refs
    )
    assert set(disclosure.descriptor_refs) == set(envelope.descriptor_refs)
    assert common.descriptor_ref in disclosure.descriptor_refs

    def receipt_for(intent: StepToolDisclosureIntent) -> str:
        return (
            "step-tool-disclosure-"
            + canonical_sha256(
                [
                    "7" * 64,
                    prepared.step.step_id,
                    intent.value,
                    "1",
                ]
            )[:48]
        )

    generic_receipt = receipt_for(StepToolDisclosureIntent.GENERIC)
    assert disclosure.policy_receipt_ref == generic_receipt

    wrong_disclosure = registry.disclose_step_tools(
        envelope=envelope,
        step_id=prepared.step.step_id,
        descriptor_refs=disclosure.descriptor_refs,
        policy_receipt_ref="step-tool-disclosure-" + "0" * 48,
        disclosed_at_unix_ms=NOW,
    )
    wrong_prepared = SimpleNamespace(
        projection_request=SimpleNamespace(
            tool_authority=FrozenStepToolAuthority(
                task_envelope=envelope.model_dump(mode="json"),
                step_disclosure=wrong_disclosure.model_dump(mode="json"),
            ),
            tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
        ),
        route=prepared.route,
        step=prepared.step,
    )
    with pytest.raises(B05CorruptionError, match="differs from"):
        port._authority(wrong_prepared)


def test_execution_materialization_is_built_once_per_live_admission(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class MemoryCache:
        def __init__(self) -> None:
            self.values = {}

        def _cached_live_value(
            self,
            execution_id,
            namespace,
            key,
            builder,
            **_options,
        ):
            cache_key = (execution_id, namespace, key)
            if cache_key not in self.values:
                self.values[cache_key] = builder()
            return self.values[cache_key]

    calls = {"route": 0, "context": 0, "budget": 0}
    original_route = ManagementRouteRegistry.materialize_task_route
    original_context = ManagementContextPolicyRegistry.materialize_task_policy
    original_budget = StaticBudgetPolicyResolver.resolve_policy

    def route(registry, **kwargs):
        calls["route"] += 1
        return original_route(registry, **kwargs)

    def context(registry, **kwargs):
        calls["context"] += 1
        return original_context(registry, **kwargs)

    def budget(resolver, **kwargs):
        calls["budget"] += 1
        return original_budget(resolver, **kwargs)

    monkeypatch.setattr(ManagementRouteRegistry, "materialize_task_route", route)
    monkeypatch.setattr(
        ManagementContextPolicyRegistry,
        "materialize_task_policy",
        context,
    )
    monkeypatch.setattr(StaticBudgetPolicyResolver, "resolve_policy", budget)

    graph = _graph(tmp_path / "data", tmp_path / "config")
    graph.issue()
    try:
        live_cache = MemoryCache()
        monkeypatch.setattr(
            graph.composition.task_store,
            "_cached_live_value",
            live_cache._cached_live_value,
        )
        calls.update(route=0, context=0, budget=0)
        first = graph.composition.resolve_execution_materialization(
            graph.execution_id
        )
        for _ in range(8):
            assert (
                graph.composition.resolve_execution_materialization(
                    graph.execution_id
                )
                is first
            )
        assert calls == {"route": 1, "context": 1, "budget": 1}
    finally:
        graph.close()


def test_web_runtime_survives_live_settings_but_rejects_task_or_backend_tamper(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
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
    graph = _graph(tmp_path / "data", tmp_path / "config")
    graph.issue()
    try:
        [kernel] = captured
        runtime = kernel.compose_web_runtime(execution_id=graph.execution_id)
        capability = runtime._authority._capability
        materialization = graph.composition.resolve_execution_materialization(
            graph.execution_id
        )
        assert capability.admission_task_settings_sha256 == (
            materialization.admission_task_settings_sha256
        )
        assert capability.route_sha256 == canonical_sha256(
            materialization.route
        )
        management_sha256 = kernel._web_root.management_sha256

        snapshot, receipt = kernel.control_settings.apply(
            {
                "agent_name_display_locale": "en",
                "child_slots_per_main": 4,
                "compression_target_tokens": 255_000,
            },
            expected_revision=1,
        )
        assert snapshot.settings.revision == receipt.settings_revision == 2
        runtime.validate()
        assert kernel._web_root.management_sha256 == management_sha256

        original_route_sha256 = capability.route_sha256
        object.__setattr__(capability, "route_sha256", "0" * 64)
        with pytest.raises(ToolGatewayDormantError):
            runtime.validate()
        object.__setattr__(
            capability,
            "route_sha256",
            original_route_sha256,
        )

        authority = runtime.search_backend._runtime_identity_authority
        runtime.search_backend._runtime_identity_authority = None
        with pytest.raises(ToolGatewayDormantError):
            runtime.validate()
        runtime.search_backend._runtime_identity_authority = authority
        runtime.validate()
    finally:
        graph.close()
