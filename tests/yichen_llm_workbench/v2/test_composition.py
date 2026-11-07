from __future__ import annotations

import copy
import json
import pickle
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import composition as composition_module
from core.yichen_llm_workbench.v2.artifacts import OutputProjectorRegistry
from core.yichen_llm_workbench.v2.budget import (
    B06DormantError,
    BudgetGovernor,
    StaticBudgetPolicyResolver,
)
from core.yichen_llm_workbench.v2.compaction import (
    ContextCompactionResult,
    SemanticCheckpointBuilder,
)
from core.yichen_llm_workbench.v2.composition import (
    CanonicalContextAuthority,
    ExecutionSettingsMaterialization,
    ManagementContextPolicyRegistry,
    ManagementRouteRegistry,
    ProductionCompositionError,
    WorkbenchV2ProductionComposition,
)
from core.yichen_llm_workbench.v2.consultation import ConsultationCrossDomainGate
from core.yichen_llm_workbench.v2.context import ContextAuthorityError
from core.yichen_llm_workbench.v2.contracts import (
    ArtifactRef,
    BudgetVector,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    ProvenanceRef,
    ProvenanceSourceKind,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    DomainEventRecord,
    DomainEventView,
    LifecycleController,
)
from core.yichen_llm_workbench.v2.steps import (
    CapabilityDisclosureSnapshot,
    FrozenRouteSnapshot,
    StepController,
    StepProjectionIntentEventData,
    StepProjectionPolicyBaseline,
)
from core.yichen_llm_workbench.v2.store import LedgerEvent, TaskExecutionStore
from core.yichen_llm_workbench.v2.store.events import CHILD_RESULT_SNAPSHOT_EVENT
from core.yichen_llm_workbench.v2.tools import (
    B03DurableToolAttemptLedger,
    InMemoryToolBudgetAuthority,
    ToolResultProjector,
    UnifiedToolExecutionGateway,
)
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_codec import (
    B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
)
from core.yichen_llm_workbench.v2.tools.registry import (
    UnifiedToolRegistry,
    task_port_tool_capability_sha256,
)
from core.yichen_llm_workbench.v2.tools.web import (
    register_web_production_management_components,
)
from tests.yichen_llm_workbench.v2.legacy_context_fixture import _large_budget_policy
from tests.yichen_llm_workbench.v2.legacy_context_cache_fixture import MemoryCache
from tests.yichen_llm_workbench.v2.test_contracts import (
    _child_identity,
    _child_name,
    _main_identity,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _catalog,
    _controller,
    _origin,
    _request,
    _task_settings,
)
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _b05_stack,
    _refresh_fence,
)
from tests.yichen_llm_workbench.v2.test_steps import _active_plan
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    EXECUTION_ID as B09_EXECUTION_ID,
    _artifact_service,
    _Backend,
    _common_descriptor,
    _EffectVerifier,
    _invocation,
    _outcome,
    _registry_context,
)


def _unsafe_values(model) -> dict[str, object]:
    return {name: getattr(model, name) for name in type(model).model_fields}


def _route(
    tool_catalog_sha256: str,
    *,
    configured_target_context_tokens: int = 256_000,
    model_option_ref: str = "model:test",
) -> FrozenRouteSnapshot:
    return FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=8,
        admission_task_settings_sha256="8" * 64,
        model_option_ref=model_option_ref,
        reasoning_option_ref="reasoning:high",
        provider_ref="provider:test",
        private_route_fingerprint="1" * 64,
        credential_generation=0,
        configured_target_context_tokens=configured_target_context_tokens,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256=task_port_tool_capability_sha256(
                task_port_ref="port:test",
                management_registry_sha256=tool_catalog_sha256,
                descriptors=(),
            ),
            tool_catalog_sha256=tool_catalog_sha256,
            allowed_tool_refs=(),
            disclosed_tool_refs=(),
            disclosure_revision=1,
        ),
    )


def _policy() -> StepProjectionPolicyBaseline:
    system = {"instructions": "Follow the registered Workbench system policy."}
    task = {"instructions": "Complete the active durable PlanItem."}
    return StepProjectionPolicyBaseline.create(
        settings_revision=8,
        admission_task_settings_sha256="8" * 64,
        tool_policy_ref="tool-policy:production-test",
        tool_policy_sha256="3" * 64,
        system_policy_ref="prompt:system-production-test",
        system_policy_content=system,
        system_policy_sha256=canonical_sha256(system),
        task_policy_ref="prompt:task-production-test",
        task_policy_content=task,
        task_policy_sha256=canonical_sha256(task),
        output_schema_ref="output-schema:production-test",
        output_schema_sha256="4" * 64,
        projection_schema_ref="projection-schema:production-test",
        projection_schema_sha256="5" * 64,
        registered_projection_ref="projection:registered-production-test",
        registered_projection_schema_sha256="6" * 64,
        context_projection_ref="projection:context-production-test",
        context_projection_schema_sha256="7" * 64,
        context_revision=0,
    )


def test_task_settings_materialization_is_per_execution_and_restart_stable(
    tmp_path,
) -> None:
    current = [
        _task_settings(
            revision=7,
            main_model_ref="model:test-old",
            reasoning_option_ref="reasoning:old",
            compression_target_tokens=128_000,
        )
    ]
    admission, task_store, _allocator, _scheduler = _controller(
        tmp_path,
        catalog=_catalog(main_name_count=2),
        task_settings_provider=lambda: current[0],
    )
    old = admission.submit(_request(key="materialize-old"), origin=_origin())
    assert old.execution_id is not None
    current[0] = _task_settings(
        revision=8,
        main_model_ref="model:test-new",
        reasoning_option_ref="reasoning:new",
        compression_target_tokens=192_000,
    )
    new = admission.submit(_request(key="materialize-new"), origin=_origin())
    assert new.execution_id is not None

    lifecycle = LifecycleController(task_store)
    route_templates = {
        model_ref: _route("a" * 64, model_option_ref=model_ref)
        for model_ref in ("model:test-old", "model:test-new")
    }
    route_registry = ManagementRouteRegistry(
        {"port:test": route_templates["model:test-old"]},
        routes_by_model_ref=route_templates,
    )
    policy_registry = ManagementContextPolicyRegistry({"port:test": _policy()})
    budget_resolver = StaticBudgetPolicyResolver(
        _large_budget_policy(settings_revision=7),
        admission=admission,
        lifecycle=lifecycle,
    )

    def materialize(execution_id: str) -> ExecutionSettingsMaterialization:
        snapshot = admission.read_admission_snapshot(execution_id)
        assert snapshot is not None
        task = task_store.load_projections(execution_id)[0].task_execution
        assert task is not None
        route = route_registry.materialize_task_route(
            task_execution=task,
            admission_snapshot=snapshot,
        )
        context_policy = policy_registry.materialize_task_policy(
            task_execution=task,
            admission_snapshot=snapshot,
        )
        budget_policy = budget_resolver.resolve_policy(
            execution_id=execution_id,
            main_agent_owner_sha256=canonical_sha256(
                task.main_agent_identity.as_ref()
            ),
        )
        assert budget_policy is not None
        return ExecutionSettingsMaterialization(
            execution_id=execution_id,
            admission=snapshot,
            route=route,
            context_policy=context_policy,
            budget_policy=budget_policy,
            admission_task_settings_sha256=(
                snapshot.task_settings_snapshot.snapshot_sha256
            ),
        )

    old_material = materialize(old.execution_id)
    new_material = materialize(new.execution_id)
    assert (
        old_material.route.model_option_ref,
        old_material.route.reasoning_option_ref,
        old_material.route.configured_target_context_tokens,
        old_material.route.settings_revision,
    ) == ("model:test-old", "reasoning:old", 128_000, 7)
    assert (
        new_material.route.model_option_ref,
        new_material.route.reasoning_option_ref,
        new_material.route.configured_target_context_tokens,
        new_material.route.settings_revision,
    ) == ("model:test-new", "reasoning:new", 192_000, 8)
    assert (
        old_material.admission_task_settings_sha256
        != new_material.admission_task_settings_sha256
    )

    # Reconstruct every ephemeral resolver after the settings update. The old
    # Task must still materialize solely from its durable admission snapshot.
    route_registry = ManagementRouteRegistry(
        {"port:test": route_templates["model:test-old"]},
        routes_by_model_ref=route_templates,
    )
    policy_registry = ManagementContextPolicyRegistry({"port:test": _policy()})
    budget_resolver = StaticBudgetPolicyResolver(
        _large_budget_policy(settings_revision=8),
        admission=admission,
        lifecycle=lifecycle,
    )
    assert materialize(old.execution_id) == old_material

    for field in ("route", "context_policy", "budget_policy"):
        values = {
            "execution_id": old_material.execution_id,
            "admission": old_material.admission,
            "route": old_material.route,
            "context_policy": old_material.context_policy,
            "budget_policy": old_material.budget_policy,
            "admission_task_settings_sha256": (
                old_material.admission_task_settings_sha256
            ),
        }
        values[field] = type(values[field]).model_construct(
            **{
                **_unsafe_values(values[field]),
                "admission_task_settings_sha256": "0" * 64,
            }
        )
        with pytest.raises(
            ProductionCompositionError,
            match="materialization is incoherent",
        ):
            ExecutionSettingsMaterialization(**values)


def test_task_port_tool_capability_survives_same_model_materialization(
    tmp_path,
) -> None:
    settings = _task_settings(revision=8, main_model_ref="model:test")
    admission, task_store, _allocator, _scheduler = _controller(
        tmp_path,
        catalog=_catalog(main_name_count=2),
        task_settings_provider=lambda: settings,
    )
    with_tools_request = _request(key="port-tools").model_copy(
        update={"task_port_ref": "port:with-tools"}
    )
    without_tools_request = _request(key="port-empty").model_copy(
        update={"task_port_ref": "port:without-tools"}
    )
    with_tools = admission.submit(with_tools_request, origin=_origin())
    without_tools = admission.submit(without_tools_request, origin=_origin())
    assert with_tools.execution_id is not None
    assert without_tools.execution_id is not None

    descriptor = _common_descriptor()
    tool_registry = UnifiedToolRegistry(clock=lambda: NOW)
    tool_registry.register_management_descriptor(descriptor)
    tool_snapshot = tool_registry.seal_management_registry()
    model_route = _route(
        tool_snapshot.registry_sha256,
        model_option_ref="model:test",
    )

    def port_route(task_port_ref: str, descriptors) -> FrozenRouteSnapshot:
        selected = tuple(descriptors)
        capability = CapabilityDisclosureSnapshot(
            capability_envelope_sha256=task_port_tool_capability_sha256(
                task_port_ref=task_port_ref,
                management_registry_sha256=tool_snapshot.registry_sha256,
                descriptors=selected,
            ),
            tool_catalog_sha256=tool_snapshot.registry_sha256,
            allowed_tool_refs=tuple(item.descriptor_ref for item in selected),
            disclosed_tool_refs=(),
            disclosure_revision=1,
        )
        return model_route.model_copy(update={"capability": capability})

    registry = ManagementRouteRegistry(
        {
            "port:with-tools": port_route(
                "port:with-tools",
                (descriptor,),
            ),
            "port:without-tools": port_route("port:without-tools", ()),
        },
        routes_by_model_ref={"model:test": model_route},
    )

    def materialize(execution_id: str) -> FrozenRouteSnapshot:
        snapshot = admission.read_admission_snapshot(execution_id)
        assert snapshot is not None
        task = task_store.load_projections(execution_id)[0].task_execution
        assert task is not None
        return registry.materialize_task_route(
            task_execution=task,
            admission_snapshot=snapshot,
        )

    tool_route = materialize(with_tools.execution_id)
    empty_route = materialize(without_tools.execution_id)
    assert tool_route.model_option_ref == empty_route.model_option_ref == "model:test"
    assert tool_route.capability.allowed_tool_refs == (
        descriptor.descriptor_ref,
    )
    assert tool_route.capability.disclosed_tool_refs == ()
    assert empty_route.capability.allowed_tool_refs == ()
    assert empty_route.capability.disclosed_tool_refs == ()
    assert (
        tool_route.capability.capability_envelope_sha256
        != empty_route.capability.capability_envelope_sha256
    )


def test_context_authority_rejects_foreign_task_port_tool_authority() -> None:
    descriptor = _common_descriptor()
    tool_registry = UnifiedToolRegistry(clock=lambda: NOW)
    tool_registry.register_management_descriptor(descriptor)
    snapshot = tool_registry.seal_management_registry()
    foreign_origin = type(descriptor.origin).model_construct(
        **{
            **_unsafe_values(descriptor.origin),
            "execution_authority_ref": "host:foreign-tool",
        }
    )
    foreign_descriptor = type(descriptor).model_construct(
        **{
            **_unsafe_values(descriptor),
            "origin": foreign_origin,
        }
    )
    capability = CapabilityDisclosureSnapshot(
        capability_envelope_sha256=task_port_tool_capability_sha256(
            task_port_ref="port:test",
            management_registry_sha256=snapshot.registry_sha256,
            descriptors=(foreign_descriptor,),
        ),
        tool_catalog_sha256=snapshot.registry_sha256,
        allowed_tool_refs=(descriptor.descriptor_ref,),
        disclosed_tool_refs=(),
        disclosure_revision=1,
    )
    route = _route(snapshot.registry_sha256).model_copy(
        update={"capability": capability}
    )
    authority = object.__new__(CanonicalContextAuthority)
    authority._tool_registry = tool_registry
    view = SimpleNamespace(
        execution_id="execution:task-port-authority",
        generation=1,
        task_execution=SimpleNamespace(
            task_port_ref="port:test",
            created_at_unix_ms=NOW,
            updated_at_unix_ms=NOW,
        ),
    )

    with pytest.raises(ContextAuthorityError, match="management authority"):
        authority._freeze_tool_authority(
            view=view,
            route=route,
            policy=_policy(),
            step_id="step:task-port-authority",
            disclosed_at_unix_ms=NOW,
        )


def test_management_route_registry_rejects_constructed_credential_mismatch() -> None:
    local = _route("a" * 64)
    local_payload = _unsafe_values(local)
    with pytest.raises(ProductionCompositionError, match="invalid route contract"):
        ManagementRouteRegistry(
            {
                "port:test": FrozenRouteSnapshot.model_construct(
                    **{**local_payload, "credential_generation": 1}
                )
            }
        )
    with pytest.raises(ProductionCompositionError, match="invalid route contract"):
        ManagementRouteRegistry(
            {
                "port:test": FrozenRouteSnapshot.model_construct(
                    **{
                        **local_payload,
                        "credential_ref": ("credential.workbench.channel." + "a" * 32),
                        "credential_generation": 0,
                    }
                )
            }
        )


def test_context_authority_recovers_b09_closed_sequence_from_canonical_chain(
    tmp_path,
    monkeypatch,
) -> None:
    descriptor = _common_descriptor()
    registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-context-authority"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    artifact_service, store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=B09_EXECUTION_ID,
        ),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={
            descriptor.descriptor_ref: _Backend(
                descriptor.descriptor_ref,
                _outcome(attempt_ref=attempt_ref),
            )
        },
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    transactions = store.read_transactions(B09_EXECUTION_ID)
    records = tuple(
        DomainEventRecord(
            transaction_sequence=transaction.sequence,
            transaction_sha256=transaction.transaction_sha256,
            generation=transaction.generation,
            event_index=event_index,
            event_id=event.event_id,
            event_type=event.event_type,
            payload=json.loads(canonical_json_bytes(event.payload)),
            payload_sha256=event.payload_sha256,
            artifact_refs=event.artifact_refs,
            occurred_at_unix_ms=event.occurred_at_unix_ms,
        )
        for transaction in transactions
        for event_index, event in enumerate(transaction.events)
    )
    last = transactions[-1]
    domain = DomainEventView(
        execution_id=B09_EXECUTION_ID,
        head_sequence=last.sequence,
        head_transaction_sha256=last.transaction_sha256,
        generation=last.generation,
        events=records,
    )
    authority = object.__new__(CanonicalContextAuthority)
    authority._task_store = store
    authority._lifecycle = object()
    authority._tool_registry = registry
    static_authority_reads = []
    original_read_artifact = store.read_artifact

    def count_static_authority_reads(execution_id, artifact):
        if artifact.media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            static_authority_reads.append(artifact)
        return original_read_artifact(execution_id, artifact)

    monkeypatch.setattr(store, "read_artifact", count_static_authority_reads)
    exchanges = authority._atomic_exchanges(
        domain,
        through_sequence=last.sequence,
        execution_id=B09_EXECUTION_ID,
        generation=last.generation,
        management_registry_sha256=registry.management_snapshot.registry_sha256,
    )
    b09_records = tuple(
        item for item in records if item.event_type == TOOL_ATTEMPT_SNAPSHOT_EVENT
    )
    assert len(exchanges) == 1
    assert exchanges[0].exchange_id == pair.pair_ref
    assert exchanges[0].closed_sequence == b09_records[-1].transaction_sequence
    assert len(static_authority_reads) == 1

    with pytest.raises(ContextAuthorityError, match="snapshot chain"):
        authority._atomic_exchanges(
            domain.model_copy(update={"events": (b09_records[-1],)}),
            through_sequence=last.sequence,
            execution_id=B09_EXECUTION_ID,
            generation=last.generation,
            management_registry_sha256=(registry.management_snapshot.registry_sha256),
        )


def _composition(
    tmp_path,
    *,
    configured_target_context_tokens: int = 256_000,
):
    stack = _b05_stack(
        tmp_path,
        task_settings_provider=(
            lambda: _task_settings(
                main_model_ref="model:test-chat",
                reasoning_option_ref="reasoning:high",
                compression_target_tokens=configured_target_context_tokens,
            )
        ),
    )
    execution_id, admission, lifecycle, leases, *_rest = stack
    tool_registry = UnifiedToolRegistry()
    projector_registry = OutputProjectorRegistry()
    register_web_production_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        checked_at_unix_ms=NOW,
    )
    tool_snapshot = tool_registry.seal_management_registry()
    projector_registry.seal()
    route_registry = ManagementRouteRegistry(
        {
            "port:test": _route(
                tool_snapshot.registry_sha256,
                configured_target_context_tokens=(
                    configured_target_context_tokens
                ),
                model_option_ref="model:test-chat",
            )
        }
    )
    policy_registry = ManagementContextPolicyRegistry({"port:test": _policy()})
    composition = WorkbenchV2ProductionComposition(
        task_store=lifecycle.task_store,
        lifecycle=lifecycle,
        admission=admission,
        lease_manager=leases,
        route_registry=route_registry,
        policy_registry=policy_registry,
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        budget_policy_resolver=StaticBudgetPolicyResolver(
            _large_budget_policy(settings_revision=8),
            admission=admission,
            lifecycle=lifecycle,
        ),
    )
    governor = composition.budget_governor
    governor.initialize_root(execution_id)
    refreshed = _refresh_fence(
        lifecycle.read_lifecycle_view(execution_id),
        stack[5],
    )
    stack = (*stack[:5], refreshed, *stack[6:])
    return stack, composition, governor


def test_pending_child_results_keep_entries_after_the_sixty_fourth(tmp_path) -> None:
    execution_id = "task:complete-child-history"
    parent = _main_identity().as_ref()
    boundary_conclusion = "c" * 32_768
    boundary_recommendations = tuple(
        f"recommendation-{index}" for index in range(256)
    )
    boundary_unresolved = tuple(f"unresolved-{index}" for index in range(256))
    boundary_artifacts = tuple(
        ArtifactRef(
            artifact_ref=f"artifact:{index + 1:064x}",
            sha256=f"{index + 1:064x}",
            media_type="text/plain",
            size_bytes=1,
        )
        for index in range(512)
    )
    boundary_provenance = tuple(
        ProvenanceRef(
            provenance_ref=f"provenance:child-boundary-{index}",
            source_kind=ProvenanceSourceKind.CHILD,
            source_ref=f"source:child-boundary-{index}",
            content_sha256=f"{index + 1:064x}",
            acquired_at_unix_ms=index,
        )
        for index in range(512)
    )
    events = []
    for index in range(66):
        sequence = index + 1
        boundary = index == 65
        result = ChildResultRecord(
            schema_version="2.0",
            child_result_record_id=f"child-result:{index:03d}",
            assignment_id=f"assignment:{index:03d}",
            task_execution_id=execution_id,
            parent_main_agent=parent,
            child_identity=_child_identity(),
            child_name_snapshot=_child_name(),
            terminal_disposition=ChildWorkDisposition.COMPLETED,
            report_missing=False,
            conclusion_summary=(
                boundary_conclusion
                if boundary
                else f"Completed delegated result {index}."
            ),
            parent_plan_recommendations=(
                boundary_recommendations if boundary else ()
            ),
            unresolved_items=boundary_unresolved if boundary else (),
            artifacts=boundary_artifacts if boundary else (),
            evidence=boundary_provenance if boundary else (),
            budget_consumed=BudgetVector(),
            budget_refunded=BudgetVector(),
            resource_state=ChildResourceState.RELEASED,
            committed_sequence=sequence,
            committed_at_unix_ms=sequence,
            committed_by_controller=True,
        )
        events.append(
            SimpleNamespace(
                transaction_sequence=sequence,
                event_type=CHILD_RESULT_SNAPSHOT_EVENT,
                payload=result.model_dump(mode="json"),
            )
        )

    from core.yichen_llm_workbench.v2.timing_diagnostics import TaskTimingCaptureOwner

    timing = TaskTimingCaptureOwner()
    timing.arm_task(execution_id, 30_000)
    store = TaskExecutionStore(tmp_path)
    authority = object.__new__(CanonicalContextAuthority)
    authority._task_store = store
    authority._lifecycle = LifecycleController(store)
    with timing.task_scope(execution_id):
        pending = authority._pending_child_results(
            SimpleNamespace(
                events=tuple(events),
                generation=1,
                head_sequence=len(events),
                head_transaction_sha256=canonical_sha256(
                    [event.payload for event in events]
                ),
            ),
            through_sequence=len(events),
            execution_id=execution_id,
            parent_main_agent=parent,
        )

    assert len(pending) == 66
    assert pending[64].assignment_id == "assignment:064"
    boundary_summary = pending[65].summary
    assert boundary_summary.conclusion == boundary_conclusion
    assert boundary_summary.plan_recommendations == boundary_recommendations
    assert boundary_summary.unresolved_items == boundary_unresolved
    assert boundary_summary.artifact_refs == boundary_artifacts
    assert boundary_summary.provenance_refs == boundary_provenance
    snapshot = timing.snapshot(execution_id)
    assert snapshot is not None
    metrics = {
        item["operation"]: item for item in snapshot["probe_metrics"]
    }
    assert metrics["composition.child-result-event-bytes"]["count"] == 66
    assert metrics["composition.child-result-event-bytes"]["total_units"] > 0
    assert metrics["composition.child-result-selected"]["count"] == 66


def test_provider_probe_subject_hash_is_not_computed_until_capture_is_active(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[object] = []
    original = composition_module.canonical_sha256

    def tracked(value):
        calls.append(value)
        return original(value)

    monkeypatch.setattr(composition_module, "canonical_sha256", tracked)
    assert composition_module._provider_projection_probe_subject(
        step_id="step:one",
        attempt_id="attempt:one",
    ) is None
    assert calls == []

    from core.yichen_llm_workbench.v2.timing_diagnostics import TaskTimingCaptureOwner

    timing = TaskTimingCaptureOwner()
    timing.arm_task("task:probe-subject", 5_000)
    with timing.task_scope("task:probe-subject"):
        subject = composition_module._provider_projection_probe_subject(
            step_id="step:one",
            attempt_id="attempt:one",
        )
    assert isinstance(subject, str) and len(subject) == 64
    assert len(calls) == 1


def test_context_authority_uses_model_rolling_note_and_restart_preserves_it(
    tmp_path,
) -> None:
    from core.yichen_llm_workbench.v2.compaction import (
        SemanticCheckpointPayload, validate_semantic_checkpoint_record,
    )
    _policy()
    stack, composition, _governor = _composition(
        tmp_path,
        configured_target_context_tokens=1,
    )
    execution_id, _admission, lifecycle, leases, *_rest = stack
    active, _fence = _active_plan(stack)
    before = lifecycle.read_lifecycle_view(execution_id)
    cut_before = composition.context_authority._cut(execution_id)

    class RollingNoteProvider:
        def __init__(self) -> None:
            self.requests = []
            self.completed = []

        def compact_context_inline(self, **request):
            self.requests.append(request)
            return ContextCompactionResult(
                rolling_note=(
                    "First model-written rolling note."
                    if len(self.requests) == 1
                    else "Second model-written note with the newer work."
                ),
                transport_step_id=f"compaction:{len(self.requests)}",
            )

        def consume_context_compaction_terminal(self, **request):
            loaded = SemanticCheckpointBuilder(
                store=TaskExecutionStore(lifecycle.task_store.data_root),
            ).load_current(execution_id)
            assert loaded is not None
            self.completed.append(
                (request["transport_step_id"], loaded[1].state.checkpoint_revision)
            )

    provider = RollingNoteProvider()
    composition.context_authority._bind_compaction_provider(provider)

    first_intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:auto-compaction",
    )
    first = lifecycle.task_store.load_checkpoint(execution_id)
    assert first is not None
    assert first.sequence == before.head_sequence
    assert first.transaction_sha256 == before.head_transaction_sha256
    assert first_intent.compaction_revision == 1

    restarted_builder = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    )
    restarted_first = restarted_builder.load_current(execution_id)
    assert restarted_first is not None
    assert restarted_first[0] == first
    payload_json = restarted_first[1].model_dump(mode="json")
    assert validate_semantic_checkpoint_record(
        first, execution_id=execution_id
    ) == restarted_first[1]
    forged = copy.deepcopy(payload_json)
    forged["state"]["rolling_note"] = "Changed rolling note."
    assert SemanticCheckpointPayload.model_validate_json(
        canonical_json_bytes(forged)
    ).state.rolling_note == "Changed rolling note."

    head = lifecycle.task_store.load_head(execution_id)
    lifecycle.task_store.commit(
        execution_id,
        (
            LedgerEvent.create(
                event_id="event:context-fact-after-checkpoint",
                event_type="test.context_fact_committed",
                payload={"fact": "durable post-checkpoint input"},
                task_execution_id=execution_id,
                occurred_at_unix_ms=NOW + 1,
            ),
        ),
        expected_sequence=head.sequence,
        expected_generation=head.generation,
        idempotency_key="context-fact-after-checkpoint",
        committed_at_unix_ms=NOW + 1,
    )
    cut_after = composition.context_authority._cut(execution_id)
    assert not composition.context_authority._lease_only_cut_successor(
        cut_before, cut_after, expected_checkpoint=first,
    )

    second_intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:auto-compaction",
    )
    restarted_second = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    ).load_current(execution_id)
    assert restarted_second is not None
    second, payload = restarted_second
    assert second.sequence == head.sequence + 1
    assert second_intent.compaction_revision == 2
    assert payload.state.checkpoint_revision == 2
    assert payload.state.rolling_note == (
        "Second model-written note with the newer work."
    )
    assert len(provider.requests) == 2
    assert provider.completed == [("compaction:1", 1), ("compaction:2", 2)]
    assert provider.requests[0]["route"] == provider.requests[1]["route"]
    assert b"First model-written rolling note." in provider.requests[1][
        "source_context_utf8"
    ]


def test_projection_intent_identity_tracks_step_not_unchanged_business_plan(tmp_path):
    stack, composition, _governor = _composition(tmp_path)
    execution_id = stack[0]
    active, _fence = _active_plan(stack)
    first, repeated, second = (
        composition.context_authority.prepare_step_projection_intent(
            execution_id,
            active_plan_item_id=active.items[0].item_id,
            step_id=step_id,
        )
        for step_id in ("step:identity-one", "step:identity-one", "step:identity-two")
    )
    assert first.plan_revision_id == second.plan_revision_id
    assert first.intent_ref == repeated.intent_ref
    assert first.intent_ref != second.intent_ref
    legacy = first.model_dump(mode="json", exclude={"intent_sha256"})
    legacy["intent_ref"] = composition_module._stable_ref(
        "step-projection-intent", first.execution_id, first.generation,
        first.plan_revision_id, first.active_plan_item_id,
    )
    restored = StepProjectionIntentEventData.model_validate_json(canonical_json_bytes({
        **legacy, "intent_sha256": canonical_sha256(legacy),
    }))
    assert restored.step_id == first.step_id
    assert restored.intent_ref != first.intent_ref


def test_reaching_the_selected_context_width_triggers_compaction(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack, composition, _governor = _composition(tmp_path)
    execution_id, _admission, _lifecycle, *_rest = stack
    active, _fence = _active_plan(stack)
    original_measure = composition_module.measure_complete_context_projection

    def measure_at_boundary(**kwargs):
        limit, _complete_tokens, source = original_measure(**kwargs)
        return limit, limit.compaction_trigger_tokens, source

    monkeypatch.setattr(
        composition_module,
        "measure_complete_context_projection",
        measure_at_boundary,
    )

    class RecordingProvider:
        def __init__(self) -> None:
            self.requests = []
            self.completed = []

        def compact_context_inline(self, **request):
            self.requests.append(request)
            return ContextCompactionResult(
                rolling_note="The boundary context was compacted.",
                transport_step_id="compaction:boundary",
            )

        def consume_context_compaction_terminal(self, **request):
            loaded = SemanticCheckpointBuilder(
                store=TaskExecutionStore(_lifecycle.task_store.data_root),
            ).load_current(execution_id)
            assert loaded is not None
            self.completed.append(request["transport_step_id"])

    provider = RecordingProvider()
    composition.context_authority._bind_compaction_provider(provider)
    intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:exact-context-boundary",
    )

    assert intent.compaction_revision == 1
    assert len(provider.requests) == 1
    assert provider.completed == ["compaction:boundary"]


def test_persisted_compaction_release_obligation_retries_without_resubmission(
    tmp_path,
) -> None:
    stack, composition, _governor = _composition(
        tmp_path,
        configured_target_context_tokens=1,
    )
    execution_id, _admission, lifecycle, leases, *_rest = stack
    active, _fence = _active_plan(stack)

    class ReleaseOnceProvider:
        def __init__(self) -> None:
            self.requests = 0
            self.release_attempts = 0

        def compact_context_inline(self, **_request):
            self.requests += 1
            return ContextCompactionResult(
                rolling_note="Durable note awaiting physical release.",
                transport_step_id="compaction:release-retry",
            )

        def consume_context_compaction_terminal(self, **request):
            assert request["transport_step_id"] == "compaction:release-retry"
            loaded = SemanticCheckpointBuilder(
                store=TaskExecutionStore(lifecycle.task_store.data_root),
            ).load_current(execution_id)
            assert loaded is not None
            assert (
                loaded[1].state.pending_transport_step_id
                == "compaction:release-retry"
            )
            self.release_attempts += 1
            if self.release_attempts == 1:
                view = lifecycle.read_lifecycle_view(execution_id)
                session = view.current_session
                assert session is not None and session.lease_id is not None
                leases.renew(
                    execution_id,
                    expected_ledger_sequence=view.head_sequence,
                    generation=view.generation,
                    lease_id=session.lease_id,
                    lease_owner_ref=session.lease_owner_ref,
                    command_id="compaction-release-retry-heartbeat",
                    observed_wall_clock_unix_ms=NOW,
                )
                raise RuntimeError("simulated physical release failure")

    provider = ReleaseOnceProvider()
    composition.context_authority._bind_compaction_provider(provider)
    with pytest.raises(RuntimeError, match="physical release failure"):
        composition.context_authority.prepare_step_projection_intent(
            execution_id,
            active_plan_item_id=active.items[0].item_id,
            step_id="step:compaction-release-retry",
        )

    pending = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    ).load_current(execution_id)
    assert pending is not None
    assert pending[1].state.pending_transport_step_id == (
        "compaction:release-retry"
    )

    intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:compaction-release-retry",
    )
    released = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    ).load_current(execution_id)
    assert released is not None
    assert released[1].state.pending_transport_step_id is None
    assert released[0].sequence < lifecycle.read_lifecycle_view(
        execution_id
    ).head_sequence
    assert intent.compaction_revision == 1
    assert provider.requests == 1
    assert provider.release_attempts == 2


def test_model_rolling_note_commit_accepts_lease_renewal_during_provider_poll(
    tmp_path,
) -> None:
    _policy()
    stack, composition, _governor = _composition(
        tmp_path,
        configured_target_context_tokens=1,
    )
    execution_id, _admission, lifecycle, leases, *_rest = stack
    active, _fence = _active_plan(stack)

    class RenewingProvider:
        def __init__(self) -> None:
            self.requests = []
            self.completed = []

        def compact_context_inline(self, **request):
            self.requests.append(request)
            view = lifecycle.read_lifecycle_view(execution_id)
            session = view.current_session
            assert session is not None and session.lease_id is not None
            leases.renew(
                execution_id,
                expected_ledger_sequence=view.head_sequence,
                generation=view.generation,
                lease_id=session.lease_id,
                lease_owner_ref=session.lease_owner_ref,
                command_id="rolling-note-provider-poll-renewal",
                observed_wall_clock_unix_ms=NOW,
            )
            return ContextCompactionResult(
                rolling_note="The model kept the current objective and next action.",
                transport_step_id="compaction:renewal",
            )

        def consume_context_compaction_terminal(self, **request):
            loaded = SemanticCheckpointBuilder(
                store=TaskExecutionStore(lifecycle.task_store.data_root),
            ).load_current(execution_id)
            assert loaded is not None
            self.completed.append(request["transport_step_id"])

    provider = RenewingProvider()
    composition.context_authority._bind_compaction_provider(provider)
    intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:compaction-renewal",
    )

    loaded = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    ).load_current(execution_id)
    assert loaded is not None
    assert loaded[1].state.rolling_note.startswith("The model kept")
    assert intent.compaction_revision == 1
    assert len(provider.requests) == 1
    assert provider.completed == ["compaction:renewal"]


def test_non_lease_write_discards_stale_model_note_and_recompacts_once(
    tmp_path,
) -> None:
    _policy()
    stack, composition, _governor = _composition(
        tmp_path,
        configured_target_context_tokens=1,
    )
    execution_id, _admission, lifecycle, *_rest = stack
    active, _fence = _active_plan(stack)

    class RacingProvider:
        def __init__(self) -> None:
            self.requests = []
            self.completed = []

        def compact_context_inline(self, **request):
            self.requests.append(request)
            if len(self.requests) == 1:
                head = lifecycle.task_store.load_head(execution_id)
                lifecycle.task_store.commit(
                    execution_id,
                    (
                        LedgerEvent.create(
                            event_id="event:business-write-during-compaction",
                            event_type="test.business_fact_committed",
                            payload={"fact": "new work arrived"},
                            task_execution_id=execution_id,
                            occurred_at_unix_ms=NOW,
                        ),
                    ),
                    expected_sequence=head.sequence,
                    expected_generation=head.generation,
                    idempotency_key="business-write-during-compaction",
                    committed_at_unix_ms=NOW,
                )
                return ContextCompactionResult(
                    rolling_note="Stale note that must never be installed.",
                    transport_step_id="compaction:stale",
                )
            return ContextCompactionResult(
                rolling_note="Fresh note written after rereading the new durable head.",
                transport_step_id="compaction:fresh",
            )

        def consume_context_compaction_terminal(self, **request):
            loaded = SemanticCheckpointBuilder(
                store=TaskExecutionStore(lifecycle.task_store.data_root),
            ).load_current(execution_id)
            self.completed.append(
                (
                    request["transport_step_id"],
                    None if loaded is None else loaded[1].state.checkpoint_revision,
                )
            )

    provider = RacingProvider()
    composition.context_authority._bind_compaction_provider(provider)
    intent = composition.context_authority.prepare_step_projection_intent(
        execution_id,
        active_plan_item_id=active.items[0].item_id,
        step_id="step:compaction-business-race",
    )

    loaded = SemanticCheckpointBuilder(
        store=TaskExecutionStore(lifecycle.task_store.data_root),
    ).load_current(execution_id)
    assert loaded is not None
    assert loaded[1].state.rolling_note.startswith("Fresh note")
    assert "Stale note" not in loaded[1].state.rolling_note
    assert intent.compaction_revision == 1
    assert len(provider.requests) == 2
    assert provider.completed == [
        ("compaction:stale", None),
        ("compaction:fresh", 1),
    ]


def test_current_context_rebuild_reuses_incremental_current_and_frozen_projections(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack, composition, governor = _composition(tmp_path)
    execution_id, admission, lifecycle, leases, *_rest = stack
    active, fence = _active_plan(stack)
    live_cache = MemoryCache()
    monkeypatch.setattr(
        lifecycle,
        "_project_live_value",
        lambda execution, namespace, lineage, **kwargs: (
            live_cache._project_live_value(
                execution, namespace, lineage, **kwargs,
            )
        ),
    )
    pre_prepare_sequences = frozenset(
        item.transaction_sequence
        for item in lifecycle.read_domain_events(
            execution_id, event_types=None,
        ).events
    )
    controller = StepController(
        admission=admission,
        domain_reader=lifecycle,
        writer=leases,
        codec=composition.b05_codec,
        route_port=composition.route_registry,
        context_port=composition.context_service,
        budget_port=governor,
        provider_executor=None,
        tool_port=None,
        effect_start_authority=None,
        revocation_port=None,
        closure_verifier=None,
        progress_policy=None,
        progress_budget=None,
        cross_domain_gate=ConsultationCrossDomainGate(
            reader=lifecycle,
            codec=composition.b05_codec,
        ),
    )
    controller.prepare_step(
        execution_id,
        plan_item_ref=active.items[0].item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="scope-projection-prepare",
        occurred_at_unix_ms=NOW,
    )

    b05_decoded_sequences: list[int] = []
    b06_decoded_sequences: list[int] = []
    b05_codec_type = type(composition.b05_codec)
    b06_codec_type = type(composition.b06_codec)
    original_b05_decode = b05_codec_type.decode_record
    original_b06_decode = b06_codec_type.decode_record

    def count_b05_decode(codec, record, *, prior_event_sources=(), artifact_store=None):
        if codec is composition.b05_codec:
            b05_decoded_sequences.append(record.transaction_sequence)
        return original_b05_decode(
            codec, record,
            prior_event_sources=prior_event_sources,
            artifact_store=artifact_store,
        )

    def count_b06_decode(codec, record):
        if codec is composition.b06_codec:
            b06_decoded_sequences.append(record.transaction_sequence)
        return original_b06_decode(codec, record)

    monkeypatch.setattr(b05_codec_type, "decode_record", count_b05_decode)
    monkeypatch.setattr(b06_codec_type, "decode_record", count_b06_decode)

    with lifecycle.task_store.read_scope(execution_id):
        cut = composition.context_authority._cut(execution_id)
        first_material = composition.context_authority._semantic_material_from_cut(
            cut,
            active_plan_item_id=active.items[0].item_id,
            step_id="step:scope-projection-cache",
            tool_disclosure_intent=active.items[0].tool_disclosure_intent,
        )
        after_first_material = (
            tuple(b05_decoded_sequences),
            tuple(b06_decoded_sequences),
        )
        second_material = composition.context_authority._semantic_material_from_cut(
            cut,
            active_plan_item_id=active.items[0].item_id,
            step_id="step:scope-projection-cache",
            tool_disclosure_intent=active.items[0].tool_disclosure_intent,
        )
        after_second_material = (
            tuple(b05_decoded_sequences),
            tuple(b06_decoded_sequences),
        )
        first_snapshot = composition.context_authority._snapshot_from_cut(
            cut, execution_id,
        )
        after_first_snapshot = (
            tuple(b05_decoded_sequences),
            tuple(b06_decoded_sequences),
        )
        second_snapshot = composition.context_authority._snapshot_from_cut(
            cut, execution_id,
        )
        after_second_snapshot = (
            tuple(b05_decoded_sequences),
            tuple(b06_decoded_sequences),
        )

    assert first_material.measurement_snapshot == second_material.measurement_snapshot
    assert first_snapshot == second_snapshot
    assert first_snapshot.b04_head_sequence < cut.view.head_sequence
    # Current state advances from the live suffix, while the frozen authority
    # slices already-verified records. A new suffix may be decoded once, but
    # neither repeated read may decode it or any older accepted record again.
    assert after_second_material == after_first_material
    assert after_second_snapshot == after_first_snapshot
    assert pre_prepare_sequences.isdisjoint(b05_decoded_sequences)
    assert pre_prepare_sequences.isdisjoint(b06_decoded_sequences)


def test_production_binding_rejects_forgery_copy_foreign_reader_and_recompose(
    tmp_path,
) -> None:
    _stack, composition, _governor = _composition(tmp_path)
    assert not composition.production_ready
    assert composition._component_graph_ready()
    assert not object.__new__(
        type(composition.b05_verifier)
    ).production_projection_composed

    copied_service = copy.copy(composition.context_service)
    assert not copied_service.production_composition_ready(reader=composition.lifecycle)
    foreign_reader = LifecycleController(composition.task_store)
    assert not composition.context_service.production_composition_ready(
        reader=foreign_reader
    )
    with pytest.raises(TypeError, match="cannot be copied"):
        copy.copy(composition)
    with pytest.raises(TypeError, match="cannot be serialized"):
        pickle.dumps(composition)
    with pytest.raises(ProductionCompositionError, match="already owned"):
        WorkbenchV2ProductionComposition(
            task_store=composition.task_store,
            lifecycle=composition.lifecycle,
            admission=composition.admission,
            lease_manager=composition.lease_manager,
            route_registry=composition.route_registry,
            policy_registry=composition.policy_registry,
            tool_registry=composition.tool_registry,
            projector_registry=composition.projector_registry,
            budget_policy_resolver=composition.budget_policy_resolver,
        )

    stitched_governor = BudgetGovernor(
        reader=composition.lifecycle,
        writer=composition.lease_manager,
        codec=composition.b06_codec,
        projector=composition.budget_projector,
        policy_resolver=composition.budget_policy_resolver,
        production_verifier=composition.b06_verifier,
        clock=lambda: NOW,
    )
    with pytest.raises(B06DormantError, match="composition is absent"):
        stitched_governor.initialize_root(_stack[0])

    route_digest = composition._route_registry_sha256
    object.__setattr__(
        composition.route_registry,
        "_registry_sha256",
        "f" * 64,
    )
    assert not composition._component_graph_ready()
    object.__setattr__(
        composition.route_registry,
        "_registry_sha256",
        route_digest,
    )
    assert composition._component_graph_ready()

    composition.projector_registry._sealed = False
    assert not composition._component_graph_ready()
    composition.projector_registry._sealed = True
    assert composition._component_graph_ready()

    budget_policy = composition.budget_policy_resolver._policy
    object.__setattr__(
        composition.budget_policy_resolver,
        "_policy",
        type(budget_policy).model_construct(
            **{
                **_unsafe_values(budget_policy),
                "settings_revision": 9,
            }
        ),
    )
    assert not composition._component_graph_ready()
    object.__setattr__(
        composition.budget_policy_resolver,
        "_policy",
        budget_policy,
    )
    assert composition._component_graph_ready()

    composition.context_service.build_final_projection = lambda _request: None
    assert not composition._component_graph_ready()
    del composition.context_service.build_final_projection
    assert composition._component_graph_ready()

    original_artifact_store = composition.context_service._artifact_store
    composition.context_service._artifact_store = object()
    assert not composition._component_graph_ready()
    composition.context_service._artifact_store = original_artifact_store


def test_production_readiness_reuses_accepted_graph_without_hashing(
    tmp_path,
    monkeypatch,
) -> None:
    from core.yichen_llm_workbench.v2 import artifacts as artifacts_module
    from core.yichen_llm_workbench.v2 import kernel as kernel_module

    _stack, composition, _governor = _composition(tmp_path)
    binding_type = type(composition.b06_verifier._production_composition)
    original_ready = binding_type.ready
    original_sha256 = composition_module.canonical_sha256
    ready_roles: list[str] = []
    hashed_values: list[object] = []

    def counted_ready(self, target, *, role: str, reader: object) -> bool:
        ready_roles.append(role)
        return original_ready(self, target, role=role, reader=reader)

    def counted_sha256(value: object) -> str:
        hashed_values.append(value)
        return original_sha256(value)

    monkeypatch.setattr(binding_type, "ready", counted_ready)
    monkeypatch.setattr(composition_module, "canonical_sha256", counted_sha256)
    monkeypatch.setattr(artifacts_module, "canonical_sha256", counted_sha256)
    monkeypatch.setattr(
        kernel_module,
        "_composition_kernel_binding_is_exact",
        lambda *_args: True,
    )

    for _ in range(20):
        assert composition.production_ready
        assert composition.route_registry.registry_sha256
        assert composition.policy_registry.registry_sha256
        assert composition.projector_registry.registry_sha256
    assert ready_roles == ["b06_verifier"] * 20
    assert hashed_values == []

    binding = composition.b06_verifier._production_composition
    object.__setattr__(binding, "_active", False)
    assert not composition.production_ready


def test_standard_port_registry_hash_is_created_only_when_sealed(monkeypatch) -> None:
    from core.yichen_llm_workbench.v2 import standard_port_authority as ports_module

    registry = ports_module.StandardPortAuthorityRegistry().seal()
    digest = registry.registry_sha256

    def unexpected_hash(_value):
        raise AssertionError("sealed caller grants must not be rehashed")

    monkeypatch.setattr(ports_module, "canonical_sha256", unexpected_hash)
    for _ in range(20):
        assert registry.registry_sha256 == digest
    with pytest.raises(ports_module.StandardPortAuthorityConfigurationError):
        registry._registry_sha256 = "0" * 64


def test_component_graph_rejects_nonexact_step_binding_verifier(tmp_path) -> None:
    _stack, composition, _governor = _composition(tmp_path)
    original = composition.step_binding_verifier
    binding = original._production_composition

    class DerivedStepBindingVerifier(type(original)):
        pass

    forged = DerivedStepBindingVerifier(
        reader=original._reader,
        codec=original._codec,
        artifact_store=original._artifact_store,
        context_service=original._context_service,
        b05_verifier=original._b05_verifier,
        authority_ref=original._authority_ref,
    )
    forged._production_composition = binding
    object.__setattr__(composition, "step_binding_verifier", forged)
    composition.b06_verifier._step_binding_verifier = forged

    assert not composition._component_graph_ready()
