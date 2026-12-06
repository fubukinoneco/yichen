from __future__ import annotations

import multiprocessing
import threading
import traceback
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace

import pytest

import core.yichen_llm_workbench.runtime as runtime_module
import core.yichen_llm_workbench.v2.kernel as kernel_module
import core.yichen_llm_workbench.v2.provider_runtime_host as provider_host_module
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    Operation,
    RuntimeConfig,
    WebSearchSettingsConfig,
)
from core.yichen_llm_workbench.search import WebSearchService
from core.yichen_llm_workbench.local_deploy.provider import LocalLlamaProviderClient
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.runtime import WorkbenchRuntime
from core.yichen_llm_workbench.v2.artifacts import OutputProjectorRegistry
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    BudgetPolicySnapshot,
    StaticBudgetPolicyResolver,
    ToolAttemptReservationProfile,
)
from core.yichen_llm_workbench.v2.composition import (
    ManagementContextPolicyRegistry,
    ManagementRouteRegistry,
    WorkbenchV2ProductionComposition,
)
from core.yichen_llm_workbench.v2.config import WorkbenchV2Settings
from core.yichen_llm_workbench.v2.consultation import (
    CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ConsultationCrossDomainGate,
    ConsultationDeadlineDecision,
    ConsultationObligationVerifier,
)
from core.yichen_llm_workbench.v2.contracts import (
    StepToolDisclosureIntent,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.effect_queue import DurableEffectClaimQueue
from core.yichen_llm_workbench.v2.kernel import (
    KernelConflictError,
    KernelControlPlanePlan,
    KernelProviderRuntimePlan,
    KernelWebRuntimePlan,
    WorkbenchV2ApplicationPort,
    create_workbench_v2_production_kernel,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    EffectStartAuthorityRegistration,
    LifecycleController,
)
from core.yichen_llm_workbench.v2.standard_port_authority import (
    StandardPortAuthorityRegistry,
)
from core.yichen_llm_workbench.v2.main_agent import (
    B05DomainVerifier,
    b05_event_registry,
)
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    build_managed_provider_wire,
)
from core.yichen_llm_workbench.v2.model_options import (
    ModelOptionCatalog,
    PrivateRouteBinding,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.planning import (
    B05_AUTHORITY_REF,
    B05EventCodec,
    PlanningController,
)
from core.yichen_llm_workbench.v2.provider_runtime import (
    ProviderRuntimeBindingError,
    ProviderRuntimePolicy,
    ProviderRuntimeRouteRegistration,
    ProviderRuntimeRouteRegistry,
)
from core.yichen_llm_workbench.v2.steps import (
    B05_PROVIDER_EFFECT_AUTHORITY_REF,
    B05_TOOL_EFFECT_AUTHORITY_REF,
    CapabilityDisclosureSnapshot,
    FrozenRouteSnapshot,
    ProviderEffectIntentVerifier,
    ToolInvocationRequest,
    ToolEffectIntentVerifier,
    StepController,
)
from core.yichen_llm_workbench.v2.tools import (
    ToolGatewayInvocation,
)
from core.yichen_llm_workbench.v2.tools.registry import (
    StepToolDisclosure,
    TaskToolEnvelope,
    UnifiedToolDescriptor,
    UnifiedToolRegistry,
    task_port_tool_capability_sha256,
)
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_ATTEMPT_WRITER_AUTHORITY_EVENT,
    WEB_ATTEMPT_SNAPSHOT_EVENT,
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    create_web_tool_attempt_reservation_profiles,
    register_web_production_management_components,
)
from core.yichen_llm_workbench.web_open import (
    ManagedProcessWebSupervisor,
    WebOpenService,
)
from tests.yichen_llm_workbench.test_web_research_flow import (
    AllowRobotsPolicy,
    BoundedReaders,
    BoundedResolver,
    OnePageTransport,
)
from tests.yichen_llm_workbench.v2.test_composition import (
    _policy,
    _route,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _task_settings,
)
from tests.yichen_llm_workbench.v2.legacy_context_fixture import _large_budget_policy
from tests.yichen_llm_workbench.v2._fresh_process_observer import (
    FreshProcessStageReporter,
    run_fresh_process,
)
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _origin,
    _request,
    _refresh_fence,
)
from tests.yichen_llm_workbench.v2.test_provider_runtime import (
    _dispatch,
)
from tests.yichen_llm_workbench.v2.test_steps import (
    _Revocation,
    _Tool,
)


class _NoopDecoder:
    __slots__ = ()

    def project_canonical_result(self, *, proof, prompt):
        del proof, prompt
        raise AssertionError("decoder is not invoked by composition tests")


def _services(*, transport: object | None = None):
    search_calls: list[str] = []

    def search_runner(query: str, *_arguments):
        search_calls.append(query)
        return []

    search_service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=search_runner,
        local_no_api_min_interval_seconds=0,
    )
    open_service = WebOpenService(
        transport=OnePageTransport() if transport is None else transport,
        resolver=BoundedResolver(),
        readers=BoundedReaders(),
        robots_policy=AllowRobotsPolicy(),
        supervisor=ManagedProcessWebSupervisor(),
    )
    return search_service, open_service, search_calls


@dataclass
class _Graph:
    stack: tuple[object, ...]
    composition: WorkbenchV2ProductionComposition
    queue: DurableEffectClaimQueue
    runtime_plan: KernelProviderRuntimePlan
    registration: ProviderRuntimeRouteRegistration
    control_plane_plan: KernelControlPlanePlan
    web_runtime_plan: KernelWebRuntimePlan
    execution_id: str
    provider_calls: list[tuple[object, ...]]
    standard_port_authority: StandardPortAuthorityRegistry | None = None
    provider_policy: ProviderRuntimePolicy | None = None
    kernel: WorkbenchV2ApplicationPort | None = None

    def issue(self) -> WorkbenchV2ApplicationPort:
        if self.kernel is not None:
            raise AssertionError("graph already issued")
        self.kernel = create_workbench_v2_production_kernel(
            composition=self.composition,
            effect_queue=self.queue,
            provider_runtime_plan=self.runtime_plan,
            provider_routes=(self.registration,),
            control_plane_plan=self.control_plane_plan,
            standard_port_authority=self.standard_port_authority,
            web_runtime_plan=self.web_runtime_plan,
            provider_policy=self.provider_policy,
        )
        return self.kernel

    def close(self) -> None:
        kernel = self.kernel
        if kernel is not None:
            kernel.stop()
            self.kernel = None


def _durable_web_recovery_snapshot(graph: _Graph) -> dict[str, object]:
    events = tuple(
        event
        for transaction in graph.composition.task_store.read_transactions(
            graph.execution_id
        )
        for event in transaction.events
    )
    plans = tuple(
        (
            str(event.payload.get("plan_sha256")),
            str(event.payload.get("fact_sha256")),
        )
        for event in events
        if event.event_type == "b12.web_runtime.managed_plan.v1"
    )
    writers = tuple(
        (
            str(event.payload.get("authority_ref")),
            str(event.payload.get("writer_epoch")),
            str(event.payload.get("sealed_secret_ref")),
            str(event.payload.get("sealed_secret_sha256")),
            str(event.payload.get("fact_sha256")),
        )
        for event in events
        if event.event_type == WEB_ATTEMPT_WRITER_AUTHORITY_EVENT
    )
    b09_facts = tuple(
        (
            str(event.payload.get("fact_sha256")),
            str(event.payload.get("record", {}).get("phase")),
            int(event.payload.get("record", {}).get("record_revision", 0)),
        )
        for event in events
        if event.event_type == TOOL_ATTEMPT_SNAPSHOT_EVENT
    )
    b12_facts = tuple(
        (
            str(event.payload.get("fact_sha256")),
            str(event.payload.get("record", {}).get("phase")),
            int(event.payload.get("record", {}).get("record_revision", 0)),
            str(
                (
                    event.payload.get("record", {}).get(
                        "backend_execution_receipt"
                    )
                    or {}
                ).get("receipt_sha256")
            ),
        )
        for event in events
        if event.event_type == WEB_ATTEMPT_SNAPSHOT_EVENT
    )
    sealed = tuple(
        graph.composition.task_store.task_path(graph.execution_id)
        .joinpath(".sealed_secrets")
        .glob("*.sealed")
    )
    provider_attempts = tuple(
        graph.composition.task_store.data_root.joinpath(
            "v2_provider_attempts", "attempts"
        ).glob("*.json")
    )
    return {
        "plans": plans,
        "writers": writers,
        "b09_facts": b09_facts,
        "b12_facts": b12_facts,
        "sealed_count": len(sealed),
        "provider_attempt_count": len(provider_attempts),
    }


def _control_plan(
    config_root: Path,
    *,
    name_catalog: NameCatalog | None = None,
    consultation_policies: dict[str, ConsultationDeadlineDecision] | None = None,
) -> KernelControlPlanePlan:
    settings_store = WorkbenchV2SettingsStore(config_root)
    settings_store.initialize(WorkbenchV2Settings())
    return KernelControlPlanePlan(
        config_dir=config_root,
        model_options=ModelOptionCatalog(
            catalog_revision=1,
            catalog_version="kernel-test",
            source="unique kernel focused test",
            options=(),
        ),
        name_catalog=(
            NameCatalog.load_managed()
            if name_catalog is None
            else name_catalog
        ),
        consultation_policies=consultation_policies or {},
    )


def _nested_effect_budget_policy() -> BudgetPolicySnapshot:
    base = _large_budget_policy(settings_revision=8)
    per_effect = base.maximum_step_attempt_reservation
    initial = BudgetLimitVector.from_overrides(
        **{
            field: getattr(per_effect, field) * 4
            for field in BudgetLimitVector.model_fields
        }
    )
    return BudgetPolicySnapshot.create(
        policy_ref="policy:test-kernel-nested-effects",
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=(
            base.admission_task_settings_sha256
        ),
        hard_limits=initial,
        initial_soft_tranche=initial,
        maximum_step_attempt_reservation=per_effect,
        maximum_continuation_tranche=base.maximum_continuation_tranche,
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
    )


def _bind_tool_attempt_profiles(
    policy: BudgetPolicySnapshot,
    *,
    management_registry_sha256: str,
    descriptors: tuple[UnifiedToolDescriptor, ...],
    additional_profiles: tuple[ToolAttemptReservationProfile, ...],
    include_soft_headroom: bool,
) -> BudgetPolicySnapshot:
    web_refs = {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF}
    web_descriptors = tuple(
        descriptor
        for descriptor in descriptors
        if descriptor.descriptor_ref in web_refs
    )
    profiles = tuple(
        sorted(
            (
                *create_web_tool_attempt_reservation_profiles(web_descriptors),
                *additional_profiles,
            ),
            key=lambda item: item.descriptor_ref,
        )
    )
    if tuple(item.descriptor_ref for item in profiles) != tuple(
        item.descriptor_ref for item in descriptors
    ):
        raise AssertionError("test Tool Attempt profiles do not cover the registry")
    peak = BudgetLimitVector.from_overrides(
        **{
            field: max(
                getattr(profile.reservation, field) for profile in profiles
            )
            for field in BudgetLimitVector.model_fields
        }
    )

    def add(
        left: BudgetLimitVector,
        right: BudgetLimitVector,
    ) -> BudgetLimitVector:
        return BudgetLimitVector.from_overrides(
            **{
                field: getattr(left, field) + getattr(right, field)
                for field in BudgetLimitVector.model_fields
            }
        )

    def componentwise_max(
        left: BudgetLimitVector,
        right: BudgetLimitVector,
    ) -> BudgetLimitVector:
        return BudgetLimitVector.from_overrides(
            **{
                field: max(getattr(left, field), getattr(right, field))
                for field in BudgetLimitVector.model_fields
            }
        )

    return BudgetPolicySnapshot.create(
        policy_ref=policy.policy_ref,
        settings_revision=policy.settings_revision,
        admission_task_settings_sha256=(
            policy.admission_task_settings_sha256
        ),
        hard_limits=add(policy.hard_limits, peak),
        initial_soft_tranche=(
            add(policy.initial_soft_tranche, peak)
            if include_soft_headroom
            else componentwise_max(
                policy.maximum_step_attempt_reservation,
                peak,
            )
        ),
        maximum_step_attempt_reservation=(
            policy.maximum_step_attempt_reservation
        ),
        maximum_continuation_tranche=componentwise_max(
            policy.maximum_continuation_tranche,
            peak,
        ),
        closure_tranche=policy.closure_tranche,
        minimum_marginal_value_bps=policy.minimum_marginal_value_bps,
        soft_warning_remaining_bps=policy.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=policy.fuse_on_unknown_dimensions,
        management_tool_registry_sha256=management_registry_sha256,
        tool_attempt_profiles=profiles,
    )


def _kernel_b05_stack(
    root: Path,
    *,
    request,
    origin,
    name_catalog: NameCatalog,
    effect_start_authorities,
    require_dispatch: bool,
    complete_startup_handoff: bool,
    wall_clock: Callable[[], int] | None,
    task_settings_provider,
):
    admission, task_store, _allocator, scheduler = _controller(
        root,
        catalog=name_catalog,
        task_settings_provider=task_settings_provider,
    )
    live_execution_ids = task_store.list_live_execution_ids()
    if live_execution_ids:
        if len(live_execution_ids) != 1:
            raise AssertionError("kernel fixture requires one live TaskExecution")
        execution_id = live_execution_ids[0]
    else:
        submitted = admission.submit(request or _request(), origin=origin)
        assert submitted.execution_id is not None
        execution_id = submitted.execution_id

    codec = B05EventCodec(b05_event_registry(), artifact_store=task_store)
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers=None,
        effect_start_authorities=effect_start_authorities(codec),
        queue_notifier=scheduler,
        consultation_reply_verifier=lambda reply, consultation, view: bool(
            reply.request_id == consultation.request_id
            and reply.task_execution_id == view.execution_id
            and reply.origin == consultation.origin
        ),
    )
    lifecycle._domain_mutation_verifiers[B05_AUTHORITY_REF] = B05DomainVerifier(
        reader=lifecycle,
        codec=codec,
    )
    lifecycle._consultation_obligation_verifiers[
        CONSULTATION_OBLIGATION_AUTHORITY_REF
    ] = ConsultationObligationVerifier(reader=lifecycle, codec=codec)
    clock = wall_clock or (lambda: NOW)
    leases = MainSessionLeaseManager(
        task_store,
        wall_clock=clock,
        lifecycle_controller=lifecycle,
    )
    if complete_startup_handoff:
        _complete_store_startup_handoff(task_store)
    fence = None
    if require_dispatch:
        fence = scheduler.dispatch_next(
            leases,
            lease_owner_ref="worker-1",
            observed_wall_clock_unix_ms=clock(),
        )
        assert fence is not None
    planning = PlanningController(
        admission=admission,
        domain_reader=lifecycle,
        writer=leases,
        codec=codec,
        cross_domain_gate=ConsultationCrossDomainGate(
            reader=lifecycle,
            codec=codec,
        ),
    )
    return execution_id, admission, lifecycle, leases, scheduler, fence, codec, planning


def _graph(
    data_root: Path,
    config_root: Path,
    *,
    require_dispatch: bool = True,
    complete_startup_handoff: bool = True,
    child_capabilities: tuple[str, ...] = (),
    consultation_policies: dict[str, ConsultationDeadlineDecision] | None = None,
    beichen_origin: bool = False,
    budget_policy: BudgetPolicySnapshot | None = None,
    wall_clock: Callable[[], int] | None = None,
    standard_port_authority: StandardPortAuthorityRegistry | None = None,
    task_settings_provider=None,
    include_tool_attempt_soft_headroom: bool = True,
    additional_tool_attempt_profiles: tuple[ToolAttemptReservationProfile, ...] = (),
    provider_policy: ProviderRuntimePolicy | None = None,
    provider_concurrency: int = 1,
    request=None,
) -> _Graph:
    name_catalog = NameCatalog.load_managed()
    queue = DurableEffectClaimQueue(data_root)
    stack = _kernel_b05_stack(
        data_root,
        request=request,
        origin=_origin(beichen=beichen_origin),
        name_catalog=name_catalog,
        effect_start_authorities=lambda codec: {
            B05_PROVIDER_EFFECT_AUTHORITY_REF: EffectStartAuthorityRegistration(
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                kind="provider",
                intent_verifier=(provider := ProviderEffectIntentVerifier(codec=codec)),
                sink=queue,
                domain_event_types=provider.domain_event_types,
            ),
            B05_TOOL_EFFECT_AUTHORITY_REF: EffectStartAuthorityRegistration(
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                kind="tool",
                intent_verifier=(tool := ToolEffectIntentVerifier(codec=codec)),
                sink=queue,
                domain_event_types=tool.domain_event_types,
            ),
        },
        require_dispatch=require_dispatch,
        complete_startup_handoff=complete_startup_handoff,
        wall_clock=wall_clock,
        task_settings_provider=(
            task_settings_provider
            or (
                lambda: _task_settings(
                    main_model_ref="model:test",
                    reasoning_option_ref="reasoning:high",
                    compression_target_tokens=256_000,
                )
            )
        ),
    )
    execution_id, admission, lifecycle, leases, *_ = stack

    channel = ChannelConfig(
        channel_id="kernel-local",
        provider_id="provider:test",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434",
        auth_kind="none",
        max_concurrent=provider_concurrency,
        models=[
            ModelSpec(
                model_id="kernel-chat",
                provider_model="kernel-chat",
                operations={Operation.CHAT},
            )
        ],
        options={"api_variant": "native"},
    )
    provider_calls: list[tuple[object, ...]] = []

    def provider_factory(*arguments):
        provider_calls.append(arguments)
        raise AssertionError("physical provider call was not authorized")

    runtime_config = RuntimeConfig(
        worker_threads=provider_concurrency,
        max_active_jobs=provider_concurrency,
        queue_capacity=4,
        max_retries=0,
    )
    channels_config = ChannelsConfig(channels=[channel])
    route_probe = WorkbenchRuntime(
        runtime_config, channels_config,
        route_definition_material_provider=lambda _channel, _model: {
            "managed_provider_wire_sha256": (
                provider_host_module.managed_provider_wire_definition_sha256()
            ),
            "child_assignment_messages_sha256": (
                provider_host_module.child_assignment_messages_definition_sha256()
            ),
        },
    )
    definition_fingerprint = route_probe.route_definition_fingerprint(
        channel,
        channel.models[0],
    )
    private_binding = PrivateRouteBinding(
        channel_id=channel.channel_id,
        provider_id=channel.provider_id,
        model_id=channel.models[0].model_id,
        adapter_id=channel.adapter,
        definition_fingerprint=definition_fingerprint,
        credential_ref=None,
        credential_generation=0,
    )

    web_runtime_plan = KernelWebRuntimePlan(
        descriptor_checked_at_unix_ms=NOW,
        registry_sealed_at_unix_ms=NOW,
    )
    tool_registry = UnifiedToolRegistry(
        clock=lambda: web_runtime_plan.registry_sealed_at_unix_ms
    )
    projector_registry = OutputProjectorRegistry()
    from core.yichen_llm_workbench.v2.provider_work_products import (
        register_provider_work_product_projector,
    )

    register_provider_work_product_projector(projector_registry)
    register_web_production_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        checked_at_unix_ms=NOW,
    )
    tool_snapshot = tool_registry.seal_management_registry()
    projector_registry.seal()
    registered_tools = {
        descriptor.descriptor_ref: descriptor
        for descriptor in tool_snapshot.descriptors
    }
    selected_tools = tuple(
        registered_tools[ref] for ref in sorted(child_capabilities)
    )
    resolved_budget_policy = budget_policy or _large_budget_policy(
        settings_revision=8
    )
    if child_capabilities:
        if resolved_budget_policy.tool_attempt_profiles:
            assert (
                resolved_budget_policy.management_tool_registry_sha256
                == tool_snapshot.registry_sha256
            )
        else:
            resolved_budget_policy = _bind_tool_attempt_profiles(
                resolved_budget_policy,
                management_registry_sha256=tool_snapshot.registry_sha256,
                descriptors=tool_snapshot.descriptors,
                additional_profiles=additional_tool_attempt_profiles,
                include_soft_headroom=include_tool_attempt_soft_headroom,
            )
    route = _route(tool_snapshot.registry_sha256).model_copy(
        update={
            "provider_ref": private_binding.provider_id,
            "private_route_fingerprint": private_binding.fingerprint(),
            "capability": _route(
                tool_snapshot.registry_sha256
            ).capability.model_copy(
                update={
                    "capability_envelope_sha256": (
                        task_port_tool_capability_sha256(
                            task_port_ref="port:test",
                            management_registry_sha256=(
                                tool_snapshot.registry_sha256
                            ),
                            descriptors=selected_tools,
                        )
                    ),
                    "allowed_tool_refs": tuple(sorted(child_capabilities)),
                    "disclosed_tool_refs": (),
                }
            ),
        }
    )
    registration = ProviderRuntimeRouteRegistration(
        route=route,
        private_route_binding=private_binding,
    )
    composition = WorkbenchV2ProductionComposition(
        task_store=lifecycle.task_store,
        lifecycle=lifecycle,
        admission=admission,
        lease_manager=leases,
        route_registry=ManagementRouteRegistry({"port:test": route}),
        policy_registry=ManagementContextPolicyRegistry({"port:test": _policy()}),
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        budget_policy_resolver=StaticBudgetPolicyResolver(
            resolved_budget_policy,
            admission=admission,
            lifecycle=lifecycle,
        ),
    )
    if require_dispatch:
        composition.budget_governor.initialize_root(execution_id)
    control_plane_plan = _control_plan(
        config_root,
        name_catalog=name_catalog,
        consultation_policies=consultation_policies,
    )
    return _Graph(
        stack=stack,
        composition=composition,
        queue=queue,
        runtime_plan=KernelProviderRuntimePlan(
            runtime_config=runtime_config,
            channels_config=channels_config,
        ),
        registration=registration,
        control_plane_plan=control_plane_plan,
        web_runtime_plan=web_runtime_plan,
        execution_id=execution_id,
        provider_calls=provider_calls,
        standard_port_authority=standard_port_authority,
        provider_policy=provider_policy,
    )








def _fresh_web_recovery_worker(
    data_root: str,
    config_root: str,
    child_capabilities: tuple[str, ...],
    budget_policy: BudgetPolicySnapshot | None,
    result_channel,
) -> None:
    reporter = FreshProcessStageReporter(result_channel)
    graph: _Graph | None = None
    payload: dict[str, object] | None = None
    primary_error: str | None = None
    cleanup_error: str | None = None
    try:
        reporter.stage("worker_started")
        graph = _graph(
            Path(data_root),
            Path(config_root),
            require_dispatch=False,
            complete_startup_handoff=False,
            child_capabilities=child_capabilities,
            budget_policy=budget_policy,
        )
        reporter.stage("graph_reopened")
        kernel = graph.issue()
        reporter.stage("kernel_issued")
        startup = kernel.startup()
        reporter.stage("startup_complete")
        restored_conflict = False
        try:
            kernel.compose_web_runtime(execution_id=graph.execution_id)
        except KernelConflictError:
            restored_conflict = True
        payload = {
            "restored_conflict": restored_conflict,
            "startup_snapshot": _durable_web_recovery_snapshot(graph),
            "startup_state": startup.startup_state,
            "startup_phases": startup.completed_recovery_phases,
            "startup_blockers": tuple(
                (item.blocker_kind, item.diagnostic)
                for item in startup.startup_blockers
            ),
        }
        reporter.stage("recovery_verified")
    except BaseException:
        primary_error = traceback.format_exc()
    finally:
        if graph is not None:
            try:
                graph.close()
            except BaseException:
                cleanup_error = traceback.format_exc()
        try:
            if primary_error is not None:
                reporter.error(primary_error, cleanup_error=cleanup_error)
            elif cleanup_error is not None:
                reporter.error(cleanup_error)
            else:
                assert payload is not None
                reporter.result("complete", payload)
        finally:
            reporter.close()


def _spawn_fresh_web_recovery(
    *,
    data_root: Path,
    config_root: Path,
    child_capabilities: tuple[str, ...] = (),
    budget_policy: BudgetPolicySnapshot | None = None,
) -> dict[str, object]:
    context = multiprocessing.get_context("spawn")
    return run_fresh_process(
        context=context,
        target=_fresh_web_recovery_worker,
        args=(
            str(data_root),
            str(config_root),
            child_capabilities,
            budget_policy,
        ),
        label="fresh-process web recovery",
        expected_stages=(
            "worker_started",
            "graph_reopened",
            "kernel_issued",
            "startup_complete",
            "recovery_verified",
            "complete",
        ),
    )


@dataclass
class _PreparedWebAttempt:
    controller: object
    prepared: object
    request: ToolInvocationRequest
    intent: object
    effect_receipt: object
    fence: object


def _active_web_plan(stack):
    (
        execution_id,
        _admission,
        lifecycle,
        _leases,
        _scheduler,
        fence,
        _codec,
        planning,
    ) = stack
    initial = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-web-plan",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    [loop_item] = initial.items
    assert loop_item.tool_disclosure_intent is StepToolDisclosureIntent.GENERIC
    active = planning.activate_plan_item(
        execution_id,
        plan_item_ref=loop_item.item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="activate-autonomous-web-plan",
        occurred_at_unix_ms=NOW,
    )
    return active, _refresh_fence(
        lifecycle.read_lifecycle_view(execution_id),
        fence,
    )


def _prepared_tool_authority(
    prepared,
) -> tuple[TaskToolEnvelope, StepToolDisclosure]:
    authority = prepared.projection_request.tool_authority
    assert authority is not None
    if (
        type(authority.runtime_envelope) is TaskToolEnvelope
        and type(authority.runtime_disclosure) is StepToolDisclosure
    ):
        return authority.runtime_envelope, authority.runtime_disclosure
    assert authority.task_envelope is not None
    assert authority.step_disclosure is not None
    return (
        TaskToolEnvelope.model_validate_json(
            canonical_json_bytes(authority.task_envelope)
        ),
        StepToolDisclosure.model_validate_json(
            canonical_json_bytes(authority.step_disclosure)
        ),
    )


_WEB_TOOL_REFS = tuple(sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF)))


def _production_web_step_controller(
    graph: _Graph,
    *,
    tool: object,
) -> StepController:
    (
        _execution_id,
        admission,
        lifecycle,
        leases,
        _scheduler,
        _fence,
        _codec,
        _planning,
    ) = graph.stack
    composition = graph.composition
    return StepController(
        admission=admission,
        domain_reader=lifecycle,
        writer=leases,
        codec=composition.b05_codec,
        route_port=composition.route_registry,
        context_port=composition.context_service,
        budget_port=composition.budget_governor,
        provider_executor=None,
        tool_port=tool,
        effect_start_authority=composition.lease_manager,
        revocation_port=_Revocation(),
        closure_verifier=None,
        progress_policy=None,
        progress_budget=None,
        cross_domain_gate=ConsultationCrossDomainGate(
            reader=lifecycle,
            codec=composition.b05_codec,
        ),
    )


def _prepare_web_attempt(
    graph: _Graph,
    *,
    arguments: dict[str, object],
    command_prefix: str,
) -> _PreparedWebAttempt:
    graph.stack = (
        *graph.stack[:5],
        _refresh_fence(
            graph.composition.lifecycle.read_lifecycle_view(graph.execution_id),
            graph.stack[5],
        ),
        *graph.stack[6:],
    )
    active, fence = _active_web_plan(graph.stack)
    controller = _production_web_step_controller(
        graph,
        tool=_Tool(crash_after_effect_once=True),
    )
    active_item = next(item for item in active.items if item.state.value == "active")
    prepared = controller.prepare_step(
        graph.execution_id,
        plan_item_ref=active_item.item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"{command_prefix}-prepare",
        occurred_at_unix_ms=NOW,
        tool_disclosure_intent=active_item.tool_disclosure_intent,
    )
    fence = _refresh_fence(
        graph.composition.lifecycle.read_lifecycle_view(graph.execution_id),
        fence,
    )
    request = ToolInvocationRequest(
        step_id=prepared.step.step_id,
        tool_ref=WEB_SEARCH_DESCRIPTOR_REF,
        arguments=arguments,
    )
    intent = controller.tool_intent(
        prepared,
        request,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"{command_prefix}-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(
        graph.composition.lifecycle.read_lifecycle_view(graph.execution_id),
        fence,
    )
    with pytest.raises(RuntimeError, match="crash after tool dispatch"):
        controller.reconcile_or_dispatch_tool(
            prepared,
            request,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id=f"{command_prefix}-effect-receipt",
            occurred_at_unix_ms=NOW,
        )
    view = graph.composition.lifecycle.read_lifecycle_view(graph.execution_id)
    effect_receipt = next(
        item
        for item in view.effect_start_receipts
        if item.idempotency_key == intent.attempt_id
    )
    return _PreparedWebAttempt(
        controller=controller,
        prepared=prepared,
        request=request,
        intent=intent,
        effect_receipt=effect_receipt,
        fence=fence,
    )


def _web_call_contract(
    graph: _Graph,
    prepared_attempt: _PreparedWebAttempt,
):
    view = graph.composition.lifecycle.read_lifecycle_view(graph.execution_id)
    envelope, disclosure = _prepared_tool_authority(
        prepared_attempt.prepared
    )
    invocation = ToolGatewayInvocation.create(
        execution_id=graph.execution_id,
        owner=prepared_attempt.prepared.step.owner,
        generation=view.generation,
        step_id=prepared_attempt.prepared.step.step_id,
        plan_item_id=prepared_attempt.prepared.activation.active_plan_item_id,
        plan_revision_id=prepared_attempt.prepared.activation.plan_revision_id,
        attempt_ref=prepared_attempt.intent.attempt_id,
        call_ref=f"call:{prepared_attempt.intent.attempt_id}",
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        task_envelope_sha256=envelope.envelope_sha256,
        step_disclosure_sha256=disclosure.disclosure_sha256,
        arguments=prepared_attempt.request.model_dump(mode="json")["arguments"],
        idempotency_key=prepared_attempt.intent.attempt_id,
        effect_intent_ref=prepared_attempt.intent.attempt_id,
        effect_intent_sha256=canonical_sha256(prepared_attempt.intent),
        effect_authorization_payload_sha256=(
            prepared_attempt.effect_receipt.authorization_payload_sha256
        ),
        requested_at_unix_ms=NOW,
    )
    return envelope, disclosure, invocation












def _provider_host_runtime_inputs(
) -> tuple[RuntimeConfig, ChannelsConfig, ChannelConfig]:
    local = ChannelConfig(
        channel_id="yichen_local",
        provider_id="yichen_local",
        adapter="llama_cpp",
        system_managed=True,
        enabled=True,
        base_url="local://llama.cpp",
        auth_kind="none",
        models=[
            ModelSpec(
                model_id="qwen3_5_0_8b_q8_0",
                provider_model="qwen3_5_0_8b_q8_0",
                operations={Operation.CHAT},
                capabilities={"cpu", "local", "structured_output"},
            )
        ],
        options={"context_size": 16_384, "threads": 1},
    )
    remote = ChannelConfig(
        channel_id="host-test-remote",
        provider_id="provider:test-remote",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434/api",
        auth_kind="none",
        models=[
            ModelSpec(
                model_id="remote-chat",
                provider_model="remote-chat",
                operations={Operation.CHAT},
            )
        ],
        options={"api_variant": "native"},
    )
    return (
        RuntimeConfig(
            worker_threads=1,
            max_active_jobs=1,
            queue_capacity=4,
            max_retries=0,
        ),
        ChannelsConfig(channels=[local, remote]),
        local,
    )


def _provider_host_local_registration(
    host: provider_host_module.ProviderRuntimeHost,
    channel: ChannelConfig,
) -> ProviderRuntimeRouteRegistration:
    model = channel.models[0]
    binding = PrivateRouteBinding(
        channel_id=channel.channel_id,
        provider_id=channel.provider_id,
        model_id=model.model_id,
        adapter_id=channel.adapter,
        definition_fingerprint=host.route_definition_fingerprint(channel, model),
        credential_ref=None,
        credential_generation=0,
    )
    route = FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=1,
        admission_task_settings_sha256="8" * 64,
        model_option_ref="model:qwen3.5-0.8b-q8_0",
        reasoning_option_ref="reasoning:managed-default",
        provider_ref=channel.provider_id,
        private_route_fingerprint=binding.fingerprint(),
        configured_target_context_tokens=16_384,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256="0" * 64,
            tool_catalog_sha256="1" * 64,
            disclosure_revision=1,
        ),
    )
    return ProviderRuntimeRouteRegistration(
        route=route,
        private_route_binding=binding,
    )


def test_provider_runtime_host_owns_one_runtime_supervisor_and_asset_manager(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    environment_factory,
) -> None:
    runtime_config, channels_config, local_channel = (
        _provider_host_runtime_inputs()
    )
    host = provider_host_module._prepare_provider_runtime_host(
        data_root=tmp_path / "data",
        resource_root=Path(__file__).resolve().parents[3],
        model_asset_root=None,
        runtime_config=runtime_config,
        channels_config=channels_config,
    )
    registration = _provider_host_local_registration(host, local_channel)
    host.bind_routes((registration,))

    owner = object()
    host._start_for_kernel(owner, (registration,))
    local_provider = host._runtime._provider_factory(
        local_channel,
        runtime_config,
    )
    remote_provider = host._runtime._provider_factory(
        channels_config.channels[1],
        runtime_config,
    )
    try:
        environment = environment_factory(tmp_path / "dispatch")
        dispatched = _dispatch(environment)
        assert type(local_provider) is LocalLlamaProviderClient
        assert local_provider.supervisor is host._local_supervisor
        assert type(remote_provider) is ProviderClient
        assert remote_provider._asset_manager is host._asset_manager
        assert host._runtime.health()["running"] is True
        assert dispatched.state == "completed"
        assert environment.harness.calls == 1
        wire_payload = build_managed_provider_wire(
            environment.prompt_bytes.decode("utf-8"),
        ).model_dump(mode="json")
        dispatched_request = environment.harness.requests[0]
        assert dispatched_request.input == {"messages": wire_payload["messages"]}
        assert dispatched_request.parameters == wire_payload["parameters"]
    finally:
        remote_provider.close()
        host._stop_for_kernel(owner)

    assert host._runtime.health()["running"] is False
    assert host._local_supervisor is not None
    assert host._local_supervisor.snapshot()["state"] == "stopped"


def test_provider_runtime_host_rejects_unmanaged_construction_and_split_roots(
    tmp_path: Path,
) -> None:
    runtime_config, channels_config, _local_channel = (
        _provider_host_runtime_inputs()
    )

    with pytest.raises(provider_host_module.ProviderRuntimeHostError, match="issuer"):
        provider_host_module.ProviderRuntimeHost(
            data_root=tmp_path / "data",
            resource_root=Path(__file__).resolve().parents[3],
            model_asset_root=None,
            runtime_config=runtime_config,
            channels_config=channels_config,
        )
    with pytest.raises(
        provider_host_module.ProviderRuntimeHostError,
        match="resource root",
    ):
        provider_host_module._prepare_provider_runtime_host(
            data_root=tmp_path / "data",
            resource_root=None,
            model_asset_root=tmp_path / "models",
            runtime_config=runtime_config,
            channels_config=channels_config,
        )


def test_provider_runtime_host_keeps_codec_route_identity_without_tokenizer_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_config, channels_config, local_channel = (
        _provider_host_runtime_inputs()
    )

    def registration(*, main_marker: str, child_marker: str, root_name: str):
        monkeypatch.setattr(
            provider_host_module,
            "managed_provider_wire_definition_sha256",
            lambda: main_marker * 64,
        )
        monkeypatch.setattr(
            provider_host_module,
            "child_assignment_messages_definition_sha256",
            lambda: child_marker * 64,
        )
        host = provider_host_module._prepare_provider_runtime_host(
            data_root=tmp_path / root_name,
            resource_root=Path(__file__).resolve().parents[3],
            model_asset_root=None,
            runtime_config=runtime_config,
            channels_config=channels_config,
        )
        registration = _provider_host_local_registration(host, local_channel)
        host.bind_routes((registration,))
        return registration

    baseline_registration = registration(
        main_marker="a", child_marker="c", root_name="baseline",
    )
    main_registration = registration(
        main_marker="b", child_marker="c", root_name="changed-main",
    )
    child_registration = registration(
        main_marker="a", child_marker="d", root_name="changed-child",
    )
    assert baseline_registration.private_route_binding.definition_fingerprint != (
        main_registration.private_route_binding.definition_fingerprint
    )
    assert baseline_registration.private_route_binding.definition_fingerprint != (
        child_registration.private_route_binding.definition_fingerprint
    )
    registry = ProviderRuntimeRouteRegistry((main_registration,))
    assert registry.resolve(main_registration.route) is main_registration
    with pytest.raises(ProviderRuntimeBindingError, match="not management-registered"):
        registry.resolve(baseline_registration.route)


def test_remote_only_host_binds_managed_wire_without_local_runtime(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_config, channels_config, _local = _provider_host_runtime_inputs()
    remote = channels_config.channels[1]
    fingerprints = []
    for marker in ("a", "b"):
        monkeypatch.setattr(
            provider_host_module, "managed_provider_wire_definition_sha256",
            lambda marker=marker: marker * 64,
        )
        host = provider_host_module._prepare_provider_runtime_host(
            data_root=tmp_path / marker, resource_root=None, model_asset_root=None,
            runtime_config=runtime_config,
            channels_config=ChannelsConfig(channels=[remote]),
        )
        assert host._local_supervisor is None
        assert host._phase == "prepared"
        assert host._route_definition_material(remote, remote.models[0]) == {
            "managed_provider_wire_sha256": marker * 64,
            "child_assignment_messages_sha256": (
                provider_host_module.child_assignment_messages_definition_sha256()
            ),
        }
        fingerprints.append(host.route_definition_fingerprint(remote, remote.models[0]))
        registration = _provider_host_local_registration(host, remote)
        owner = object()
        host._start_for_kernel(owner, (registration,))
        try:
            assert host._is_exact_for(
                owner, data_root=tmp_path / marker, resource_root=None,
                model_asset_root=None, runtime_config=runtime_config,
                channels_config=ChannelsConfig(channels=[remote]),
            )
            assert host._runtime.health()["running"] is True
        finally:
            host._stop_for_kernel(owner)
    assert fingerprints[0] != fingerprints[1]


def test_kernel_data_and_config_roots_are_independently_exclusive(
    tmp_path: Path,
) -> None:
    first = _graph(tmp_path / "data-a", tmp_path / "config-a")
    kernel = first.issue()
    alternate_control_plane = _control_plan(tmp_path / "config-b")
    second = _graph(tmp_path / "data-b", tmp_path / "config-c")
    try:
        with pytest.raises(KernelConflictError, match="data or config root"):
            create_workbench_v2_production_kernel(
                composition=first.composition,
                effect_queue=first.queue,
                provider_runtime_plan=first.runtime_plan,
                provider_routes=(first.registration,),
                control_plane_plan=alternate_control_plane,
            )
        with pytest.raises(KernelConflictError, match="data or config root"):
            create_workbench_v2_production_kernel(
                composition=second.composition,
                effect_queue=second.queue,
                provider_runtime_plan=second.runtime_plan,
                provider_routes=(second.registration,),
                control_plane_plan=first.control_plane_plan,
            )
        assert type(kernel) is WorkbenchV2ApplicationPort
    finally:
        first.close()
        second.close()


@pytest.mark.parametrize("conflict_axis", ["data", "config"])
def test_kernel_root_reservations_are_atomic_during_concurrent_construction(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    conflict_axis: str,
) -> None:
    start = threading.Barrier(3)
    entered = threading.Event()
    release = threading.Event()
    constructor_calls: list[object] = []
    constructor_lock = threading.Lock()

    class BlockingKernel:
        def __init__(self, *, _ticket, **_kwargs):
            assert kernel_module._consume_kernel_ticket(_ticket)
            with constructor_lock:
                constructor_calls.append(self)
            entered.set()
            assert release.wait(timeout=2)

        def _activate(self):
            return None

        def _assert_integrity(self):
            return None

    monkeypatch.setattr(kernel_module, "WorkbenchV2ProductionKernel", BlockingKernel)
    data_roots = (
        (tmp_path / "shared-data",) * 2
        if conflict_axis == "data"
        else (tmp_path / "data-a", tmp_path / "data-b")
    )
    config_roots = (
        (tmp_path / "config-a", tmp_path / "config-b")
        if conflict_axis == "data"
        else (tmp_path / "shared-config",) * 2
    )
    kwargs = (
        {
            "composition": SimpleNamespace(
                task_store=SimpleNamespace(data_root=data_roots[0])
            ),
            "control_plane_plan": SimpleNamespace(config_dir=config_roots[0]),
        },
        {
            "composition": SimpleNamespace(
                task_store=SimpleNamespace(data_root=data_roots[1])
            ),
            "control_plane_plan": SimpleNamespace(config_dir=config_roots[1]),
        },
    )

    def create(arguments):
        start.wait(timeout=2)
        return create_workbench_v2_production_kernel(**arguments)

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(create, arguments) for arguments in kwargs]
        start.wait(timeout=2)
        assert entered.wait(timeout=2)
        release.set()
        outcomes: list[object] = []
        for future in futures:
            try:
                outcomes.append(future.result(timeout=2))
            except Exception as error:
                outcomes.append(error)
    assert len(constructor_calls) == 1
    assert sum(isinstance(item, WorkbenchV2ApplicationPort) for item in outcomes) == 1
    conflicts = [item for item in outcomes if isinstance(item, KernelConflictError)]
    assert len(conflicts) == 1
    assert "data or config root" in str(conflicts[0])


def test_kernel_constructor_failure_atomically_releases_both_root_reservations(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    arguments = {
        "composition": SimpleNamespace(
            task_store=SimpleNamespace(data_root=tmp_path / "data")
        ),
        "control_plane_plan": SimpleNamespace(config_dir=tmp_path / "config"),
    }

    class FailingKernel:
        def __init__(self, *, _ticket, **_kwargs):
            assert kernel_module._consume_kernel_ticket(_ticket)
            raise RuntimeError("constructor failed")

    monkeypatch.setattr(kernel_module, "WorkbenchV2ProductionKernel", FailingKernel)
    with pytest.raises(RuntimeError, match="constructor failed"):
        create_workbench_v2_production_kernel(**arguments)

    class RecoveredKernel:
        def __init__(self, *, _ticket, **_kwargs):
            assert kernel_module._consume_kernel_ticket(_ticket)

        def _activate(self):
            return None

        def _assert_integrity(self):
            return None

    monkeypatch.setattr(kernel_module, "WorkbenchV2ProductionKernel", RecoveredKernel)
    recovered = create_workbench_v2_production_kernel(**arguments)
    assert type(recovered) is WorkbenchV2ApplicationPort


def test_kernel_constructor_failure_stops_started_provider_runtime(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(tmp_path / "data", tmp_path / "config")
    real_runtime = provider_host_module.WorkbenchRuntime
    created: list[object] = []

    class TrackingRuntime(real_runtime):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.stopped_after_failure = False
            created.append(self)

        def stop(self):
            self.stopped_after_failure = True
            return super().stop()

    def fail_credential_initialize(_self):
        raise RuntimeError("synthetic credential initialization failure")

    with monkeypatch.context() as patch:
        patch.setattr(provider_host_module, "WorkbenchRuntime", TrackingRuntime)
        patch.setattr(
            kernel_module.CredentialStore,
            "initialize",
            fail_credential_initialize,
        )
        with pytest.raises(RuntimeError, match="credential initialization failure"):
            create_workbench_v2_production_kernel(
                composition=graph.composition,
                effect_queue=graph.queue,
                provider_runtime_plan=graph.runtime_plan,
                provider_routes=(graph.registration,),
                control_plane_plan=graph.control_plane_plan,
                web_runtime_plan=graph.web_runtime_plan,
            )
    assert len(created) == 1
    assert created[0].stopped_after_failure is True
    kernel = graph.issue()
    assert type(kernel) is WorkbenchV2ApplicationPort
    graph.close()


def test_provider_start_failure_cleanly_withdraws_host_and_releases_roots(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(tmp_path / "data", tmp_path / "config")
    runtime_config, channels_config, local_channel = (
        _provider_host_runtime_inputs()
    )
    repository_root = Path(__file__).resolve().parents[3]
    real_runtime = provider_host_module.WorkbenchRuntime
    observed: dict[str, object] = {}

    class FailAfterPhysicalStartRuntime(real_runtime):
        def start(self):
            host = self._provider_factory.__self__
            supervisor = host._local_supervisor
            assert supervisor is not None
            assert supervisor._accepting is True
            observed["host"] = host
            observed["supervisor_started"] = True
            super().start()
            raise RuntimeError("synthetic runtime start failure")

        def stop(self, *args, **kwargs):
            observed["runtime_stop_attempted"] = True
            return super().stop(*args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(
            provider_host_module,
            "WorkbenchRuntime",
            FailAfterPhysicalStartRuntime,
        )
        host = provider_host_module._prepare_provider_runtime_host(
            data_root=graph.composition.task_store.data_root,
            resource_root=repository_root,
            model_asset_root=None,
            runtime_config=runtime_config,
            channels_config=channels_config,
        )
        registration = _provider_host_local_registration(host, local_channel)
        with pytest.raises(
            KernelConflictError,
            match="provider runtime host could not start",
        ):
            create_workbench_v2_production_kernel(
                composition=graph.composition,
                effect_queue=graph.queue,
                provider_runtime_plan=KernelProviderRuntimePlan(
                    runtime_config=runtime_config,
                    channels_config=channels_config,
                    resource_root=str(repository_root),
                ),
                provider_routes=(registration,),
                provider_runtime_host=host,
                control_plane_plan=graph.control_plane_plan,
                web_runtime_plan=graph.web_runtime_plan,
            )

    assert observed == {
        "host": host,
        "supervisor_started": True,
        "runtime_stop_attempted": True,
    }
    assert host._phase == "retired"
    assert host._owner is None
    assert not provider_host_module._provider_runtime_host_is_issued(host)
    assert host._runtime.health()["running"] is False
    assert runtime_module._v2_owned_runtime_is_unclaimed(host._runtime)
    assert host._local_supervisor is not None
    assert host._local_supervisor.snapshot()["state"] == "stopped"
    assert host._local_supervisor._accepting is False

    replacement = graph.issue()
    assert type(replacement) is WorkbenchV2ApplicationPort
    graph.close()


def test_provider_start_failure_with_uncertain_cleanup_poisons_both_roots(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(tmp_path / "data", tmp_path / "config")
    runtime_config, channels_config, local_channel = (
        _provider_host_runtime_inputs()
    )
    repository_root = Path(__file__).resolve().parents[3]
    real_runtime = provider_host_module.WorkbenchRuntime
    observed: dict[str, object] = {}

    class FailWithUncertainRuntime(real_runtime):
        def start(self):
            host = self._provider_factory.__self__
            supervisor = host._local_supervisor
            assert supervisor is not None
            assert supervisor._accepting is True
            observed["host"] = host
            observed["supervisor_started"] = True
            super().start()
            raise RuntimeError("synthetic runtime start failure")

        def stop(self, *args, **kwargs):
            del args, kwargs
            observed["runtime_stop_attempted"] = True
            raise RuntimeError("synthetic runtime stop failure")

    with monkeypatch.context() as patch:
        patch.setattr(
            provider_host_module,
            "WorkbenchRuntime",
            FailWithUncertainRuntime,
        )
        host = provider_host_module._prepare_provider_runtime_host(
            data_root=graph.composition.task_store.data_root,
            resource_root=repository_root,
            model_asset_root=None,
            runtime_config=runtime_config,
            channels_config=channels_config,
        )
        registration = _provider_host_local_registration(host, local_channel)
        with pytest.raises(
            KernelConflictError,
            match="provider cleanup was incomplete",
        ):
            create_workbench_v2_production_kernel(
                composition=graph.composition,
                effect_queue=graph.queue,
                provider_runtime_plan=KernelProviderRuntimePlan(
                    runtime_config=runtime_config,
                    channels_config=channels_config,
                    resource_root=str(repository_root),
                ),
                provider_routes=(registration,),
                provider_runtime_host=host,
                control_plane_plan=graph.control_plane_plan,
                web_runtime_plan=graph.web_runtime_plan,
            )

    try:
        assert observed == {
            "host": host,
            "supervisor_started": True,
            "runtime_stop_attempted": True,
        }
        assert host._phase == "failed"
        assert host._owner is not None
        assert provider_host_module._provider_runtime_host_is_issued(host)
        assert host._runtime.health()["running"] is True
        assert host._local_supervisor is not None
        assert host._local_supervisor.snapshot()["state"] == "stopped"
        assert host._local_supervisor._accepting is False
        for data_root, config_root in (
            (
                graph.composition.task_store.data_root,
                tmp_path / "alternate-config",
            ),
            (tmp_path / "alternate-data", graph.control_plane_plan.config_dir),
        ):
            with pytest.raises(KernelConflictError, match="data or config root"):
                create_workbench_v2_production_kernel(
                    composition=SimpleNamespace(
                        task_store=SimpleNamespace(data_root=data_root)
                    ),
                    control_plane_plan=SimpleNamespace(config_dir=config_root),
                )
    finally:
        # The broker remains poisoned; this only avoids retaining a test executor.
        real_runtime.stop(host._runtime)


def test_kernel_activation_failure_poisoned_roots_cannot_be_reissued(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    arguments = {
        "composition": SimpleNamespace(
            task_store=SimpleNamespace(data_root=tmp_path / "data")
        ),
        "control_plane_plan": SimpleNamespace(config_dir=tmp_path / "config"),
    }

    class PartiallyActivatedKernel:
        def __init__(self, *, _ticket, **_kwargs):
            assert kernel_module._consume_kernel_ticket(_ticket)

        def _activate(self):
            raise RuntimeError("activation failed after publication")

    monkeypatch.setattr(
        kernel_module,
        "WorkbenchV2ProductionKernel",
        PartiallyActivatedKernel,
    )
    with pytest.raises(RuntimeError, match="activation failed"):
        create_workbench_v2_production_kernel(**arguments)

    with pytest.raises(KernelConflictError, match="data or config root"):
        create_workbench_v2_production_kernel(**arguments)
























def _fresh_web_restore_then_retire_worker(
    data_root: str,
    config_root: str,
    execution_id: str,
    result_channel,
) -> None:
    from core.yichen_llm_workbench.v2.contracts import (
        CleanupContinuationState,
        TerminalDisposition,
    )
    from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerRecord

    reporter = FreshProcessStageReporter(result_channel)
    patch = pytest.MonkeyPatch()
    graph: _Graph | None = None
    payload: dict[str, object] | None = None
    primary_error: str | None = None
    cleanup_error: str | None = None
    restored_snapshots: list[dict[str, object]] = []
    try:
        reporter.stage("worker_started")
        graph = _graph(
            Path(data_root),
            Path(config_root),
            require_dispatch=False,
            complete_startup_handoff=False,
        )
        assert graph.execution_id == execution_id
        reporter.stage("graph_reopened")
        kernel_type = kernel_module.WorkbenchV2ProductionKernel
        original_restore = kernel_type._restore_durable_tool_runtime_graphs

        def observe_restored_runtime(self, execution_ids):
            original_restore(self, execution_ids)
            assert execution_id in execution_ids
            runtime = self._web_runtimes[execution_id]
            assert kernel_module._kernel_owns_web_runtime(self, runtime)
            with pytest.raises(KernelConflictError, match="already owns a web runtime"):
                self.compose_web_runtime(execution_id=execution_id)
            restored_snapshots.append(_durable_web_recovery_snapshot(graph))
            reporter.stage("runtime_restored")

        patch.setattr(
            kernel_type,
            "_restore_durable_tool_runtime_graphs",
            observe_restored_runtime,
        )
        application = graph.issue()
        reporter.stage("kernel_issued")
        startup = application.startup()
        reporter.stage("startup_complete")
        assert len(restored_snapshots) == 1
        final_store = graph.composition.admission.scheduler._final_store
        record = final_store.load_record(execution_id)
        assert type(record) is FinalLedgerRecord
        # Restart abort uses a cancel intent but closes as failed, not caller-cancelled.
        assert record.terminal_disposition is TerminalDisposition.FAILED
        assert record.terminal_reason == (
            "The previous process ended. This one-shot task will not be resumed."
        )
        cleanup = final_store.load_cleanup_continuation(record)
        assert cleanup.state is CleanupContinuationState.COMPLETED
        assert not graph.composition.task_store.has_live_task(execution_id)
        provider_attempts = tuple(
            graph.composition.task_store.data_root.joinpath(
                "v2_provider_attempts", "attempts"
            ).glob("*.json")
        )
        assert not provider_attempts
        assert graph.provider_calls == []
        payload = {
            "restored_snapshot": restored_snapshots[0],
            "startup_state": startup.startup_state,
            "startup_blockers": tuple(
                (item.blocker_kind, item.diagnostic)
                for item in startup.startup_blockers
            ),
            "terminal_disposition": record.terminal_disposition.value,
            "cleanup_state": cleanup.state.value,
            "live_present": False,
            "provider_attempt_count": len(provider_attempts),
        }
        reporter.stage("recovery_verified")
    except BaseException:
        primary_error = traceback.format_exc()
    finally:
        if graph is not None:
            try:
                graph.close()
            except BaseException:
                cleanup_error = traceback.format_exc()
        patch.undo()
        try:
            if primary_error is not None:
                reporter.error(primary_error, cleanup_error=cleanup_error)
            elif cleanup_error is not None:
                reporter.error(cleanup_error)
            else:
                assert payload is not None
                reporter.result("complete", payload)
        finally:
            reporter.close()














