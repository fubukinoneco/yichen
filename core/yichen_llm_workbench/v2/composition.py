from __future__ import annotations

import logging
import hashlib
import threading
from collections.abc import Mapping
from dataclasses import dataclass, replace
from types import MappingProxyType
from typing import Any

from .admission import AdmissionController, AdmissionSnapshot
from .artifacts import ArtifactSourceKind, OutputProjectorRegistry
from .budget import (
    B06_AUTHORITY_REF,
    B05ContinuationReviewBindingVerifier,
    B06DomainVerifier,
    B06EventCodec,
    BudgetGovernor,
    BudgetLedgerProjector,
    BudgetPolicySnapshot,
    DurableStepGrantBindingVerifier,
    StaticBudgetPolicyResolver,
    _read_budget_projection,
    b06_event_registry,
)
from .compaction import (
    AtomicContextExchange,
    AtomicExchangeKind,
    AtomicExchangeTerminalState,
    ChildContextSummary,
    CompactionError,
    ContextCompactionProviderError,
    ContextCompactionResult,
    RollingCompactionFacts,
    SemanticCheckpointBuilder,
    SemanticCheckpointPayload,
    validate_semantic_checkpoint_record,
)
from .consultation import ConsultationResolutionEventData
from .context import (
    ChildAssignmentContext,
    ContextArtifactService,
    ContextAuthorityError,
    ContextAuthoritySnapshot,
    PendingChildResultContext,
    TrustedPromptFragment,
    measure_complete_context_projection,
)
from .context_contracts import ModelSafeChildAllocationGuidance
from .contracts import (
    ArtifactRef,
    ChildAssignment,
    ChildResultRecord,
    ChildWorkDisposition,
    PlanItemState,
    ProvenanceRef,
    StepToolDisclosureIntent,
    TaskExecution,
    TaskLifecycleState,
    TaskOriginKind,
    canonical_json_bytes,
    canonical_sha256,
    _is_runtime_accepted_contract,
)
from .lifecycle import DomainEventView, LifecycleController
from .leases import (
    MainSessionLeaseManager,
    _verify_lease_renewal_suffix,
)
from .main_agent import B05DomainVerifier, b05_event_registry
from .planning import (
    B05_AUTHORITY_REF,
    B05EventCodec,
    PlanCommittedEventData,
    require_autonomous_loop_plan,
)
from .steps import (
    CursorKind,
    FrozenRouteSnapshot,
    FrozenStepToolAuthority,
    StepProjectionIntentEventData,
    StepProjectionPolicyBaseline,
    StepProjectionPreparedEventData,
    StepCursorEventData,
    StepClosedEventData,
    StepPreparedEventData,
    TASK_TOOL_CATALOG_MEDIA_TYPE,
    context_projection_request_from_intent,
)
from .store import LedgerConflictError, TaskExecutionStore
from .store.events import CHILD_RESULT_SNAPSHOT_EVENT, INBOX_CONSUMED_EVENT
from .store.projections import CHILD_ASSIGNMENT_SNAPSHOT_EVENT
from .tools.execution_gateway import (
    _hydrate_b09_tool_attempt_fact,
    _parse_b09_tool_attempt_fact,
    B03TaskRoutedToolVerifierPorts,
    GatewayAttemptPhase,
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
)
from .tools.result_projection import tool_result_feedback
from .tools.registry import (
    _AcceptedTaskToolCatalog,
    _AcceptedTaskToolCatalogCell,
    StepToolDisclosure,
    TaskToolEnvelope,
    ToolEnvelopeViolation,
    TaskToolEnvelopeRequest,
    UnifiedToolRegistry,
    controller_step_disclosure_refs,
    task_tool_catalog_cache_key,
    task_port_tool_capability_sha256,
)
from .timing_diagnostics import (
    probe_capture_active,
    probe_operation,
    probe_subject,
    probed,
    record_probe_metric,
)


CONTEXT_AUTHORITY_REF = "workbench:v2:canonical-context-authority"


_LOG = logging.getLogger(__name__)


def _provider_projection_probe_subject(
    *,
    step_id: str,
    attempt_id: str,
) -> str | None:
    if not probe_capture_active():
        return None
    return canonical_sha256(
        {
            "kind": "provider-projection-read.v1",
            "step_id": step_id,
            "attempt_id": attempt_id,
        }
    )


def _domain_event_suffix(
    domain: DomainEventView,
    *,
    after_sequence: int,
    through_sequence: int,
) -> tuple[Any, ...]:
    suffix = []
    for event in reversed(domain.events):
        if event.transaction_sequence > through_sequence:
            continue
        if event.transaction_sequence <= after_sequence:
            break
        suffix.append(event)
    suffix.reverse()
    return tuple(suffix)


def _domain_projection_head(
    domain: DomainEventView,
    *,
    through_sequence: int,
) -> str:
    if through_sequence == domain.head_sequence:
        return domain.head_transaction_sha256
    anchor = next(
        (
            event.transaction_sha256
            for event in reversed(domain.events)
            if event.transaction_sequence <= through_sequence
        ),
        f"generation:{domain.generation}:no-domain-events",
    )
    # A pure B04 suffix has no DomainEventRecord of its own. The projection
    # cell only needs an immutable cut identity, not a fabricated ledger hash.
    return f"domain-cut:{through_sequence}:{anchor}"


def _decoded_b05_suffix(state, *, after_sequence: int) -> tuple[Any, ...]:
    suffix = []
    for event in reversed(state.decoded_events):
        if event.record.transaction_sequence <= after_sequence:
            break
        suffix.append(event)
    suffix.reverse()
    return tuple(suffix)


class ProductionCompositionError(RuntimeError):
    pass


def _validated_task_settings(
    task_execution: TaskExecution,
    admission: AdmissionSnapshot,
):
    settings = admission.task_settings_snapshot
    if (
        admission.execution_id != task_execution.execution_id
        or admission.request.task_port_ref != task_execution.task_port_ref
        or task_execution.admission_task_settings_sha256
        != settings.snapshot_sha256
    ):
        raise ProductionCompositionError(
            "TaskExecution and durable admission Task settings differ"
        )
    return settings


@dataclass(frozen=True, slots=True)
class ExecutionSettingsMaterialization:
    """One ephemeral projection of the single durable admission settings fact."""

    execution_id: str
    admission: AdmissionSnapshot
    route: FrozenRouteSnapshot
    context_policy: StepProjectionPolicyBaseline
    budget_policy: BudgetPolicySnapshot
    admission_task_settings_sha256: str

    def __post_init__(self) -> None:
        settings = self.admission.task_settings_snapshot
        if (
            self.execution_id != self.admission.execution_id
            or self.admission_task_settings_sha256 != settings.snapshot_sha256
            or self.route.admission_task_settings_sha256
            != self.admission_task_settings_sha256
            or self.context_policy.admission_task_settings_sha256
            != self.admission_task_settings_sha256
            or self.budget_policy.admission_task_settings_sha256
            != self.admission_task_settings_sha256
            or self.route.settings_revision != settings.settings_revision
            or self.context_policy.settings_revision != settings.settings_revision
            or self.budget_policy.settings_revision != settings.settings_revision
            or self.route.model_option_ref != settings.default_main_model_ref
            or self.route.reasoning_option_ref
            != settings.default_reasoning_option_ref
            or self.route.configured_target_context_tokens
            != settings.compression_target_tokens
        ):
            raise ProductionCompositionError(
                "execution route/context/budget materialization is incoherent"
            )


class _ExecutionSettingsMaterializationCell:
    """Bounded current-admission slot retained only by the live Task epoch."""

    __slots__ = ("_admission", "_identity", "_lock", "_value")

    def __init__(self) -> None:
        self._admission: AdmissionSnapshot | None = None
        self._identity: tuple[object, ...] | None = None
        self._lock = threading.Lock()
        self._value: ExecutionSettingsMaterialization | None = None

    def resolve(
        self,
        *,
        admission: AdmissionSnapshot,
        identity: tuple[object, ...],
        builder,
    ) -> ExecutionSettingsMaterialization:
        with self._lock:
            if (
                self._admission == admission
                and self._identity == identity
                and type(self._value) is ExecutionSettingsMaterialization
            ):
                return self._value
            value = builder()
            if type(value) is not ExecutionSettingsMaterialization:
                raise ProductionCompositionError(
                    "execution materialization builder returned a foreign value"
                )
            self._admission = admission
            self._identity = identity
            self._value = value
            return value


def _kernel_tool_verifier_ports_ready(
    composition: "WorkbenchV2ProductionComposition",
) -> bool:
    verifier = composition.b06_verifier
    ports = verifier._dispatch_binding_verifier
    continuation = composition.continuation_binding_verifier
    continuation_ready = bool(
        type(continuation) is B05ContinuationReviewBindingVerifier
        and continuation._reader is composition.lifecycle
        and continuation._codec is composition.b05_codec
        and verifier._continuation_binding_verifier is continuation
    )
    if composition._kernel_binding is None:
        return continuation_ready and all(
            item is None
            for item in (
                ports,
                verifier._progress_binding_verifier,
                verifier._usage_measurement_verifier,
                verifier._child_closure_verifier,
                verifier._unpublished_child_tranche_verifier,
            )
        )
    from .kernel import _composition_kernel_tool_ports_are_exact

    return bool(
        type(ports) is B03TaskRoutedToolVerifierPorts
        and continuation_ready
        and verifier._progress_binding_verifier is ports
        and verifier._usage_measurement_verifier is ports
        and verifier._child_closure_verifier is None
        and verifier._unpublished_child_tranche_verifier is None
        and ports._store is composition.task_store
        and ports._lifecycle is composition.lifecycle
        and _composition_kernel_tool_ports_are_exact(
            composition._kernel_binding,
            composition,
            ports,
        )
    )


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


class ManagementRouteRegistry:
    """Sealed management-time routes keyed by the authenticated Task port."""

    __slots__ = ("_routes", "_model_routes", "_registry_sha256", "_sealed")

    @staticmethod
    def _validate_route(route: object) -> FrozenRouteSnapshot:
        if type(route) is not FrozenRouteSnapshot:
            raise ProductionCompositionError("route registry contains a foreign type")
        if _is_runtime_accepted_contract(route):
            return route
        try:
            validated = FrozenRouteSnapshot.model_validate_json(
                canonical_json_bytes(route)
            )
        except (TypeError, ValueError) as exc:
            raise ProductionCompositionError(
                "route registry contains an invalid route contract"
            ) from exc
        if validated != route:
            raise ProductionCompositionError("route registry route is not canonical")
        return route

    def __init__(
        self,
        routes: Mapping[str, FrozenRouteSnapshot],
        *,
        routes_by_model_ref: Mapping[str, FrozenRouteSnapshot] | None = None,
    ) -> None:
        if type(routes) is not dict or not routes:
            raise ProductionCompositionError("route registry must be a non-empty dict")
        self._sealed = False
        normalized: dict[str, FrozenRouteSnapshot] = {}
        for task_port_ref, route in routes.items():
            if not isinstance(task_port_ref, str) or not task_port_ref:
                raise ProductionCompositionError("route registry key is invalid")
            normalized[task_port_ref] = self._validate_route(route)
        self._routes = MappingProxyType(normalized)
        model_source = (
            {route.model_option_ref: route for route in normalized.values()}
            if routes_by_model_ref is None
            else routes_by_model_ref
        )
        if type(model_source) is not dict or not model_source:
            raise ProductionCompositionError("model route registry must be non-empty")
        model_routes: dict[str, FrozenRouteSnapshot] = {}
        for model_option_ref, route in model_source.items():
            if (
                not isinstance(model_option_ref, str)
                or not model_option_ref
                or route.model_option_ref != model_option_ref
            ):
                raise ProductionCompositionError("model route registry key is invalid")
            model_routes[model_option_ref] = self._validate_route(route)
        if any(
            route.model_option_ref not in model_routes
            for route in normalized.values()
        ):
            raise ProductionCompositionError(
                "Task port default route is absent from the model registry"
            )
        self._model_routes = MappingProxyType(model_routes)
        self._registry_sha256 = self._current_registry_sha256()
        self._sealed = True

    def _current_registry_sha256(self) -> str:
        return canonical_sha256(
            {
                "task_port_defaults": {
                    key: self._routes[key].model_dump(mode="json")
                    for key in sorted(self._routes)
                },
                "model_routes": {
                    key: self._model_routes[key].model_dump(mode="json")
                    for key in sorted(self._model_routes)
                },
            }
        )

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProductionCompositionError("route registry is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("route registry cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("route registry cannot be copied")

    def __reduce__(self):
        raise TypeError("route registry cannot be serialized")

    @property
    def registry_sha256(self) -> str:
        return self._registry_sha256

    @property
    def settings_revisions(self) -> frozenset[int]:
        _ = self.registry_sha256
        return frozenset(
            route.settings_revision for route in self._model_routes.values()
        )

    def materialize_task_route(
        self,
        *,
        task_execution: TaskExecution,
        admission_snapshot: AdmissionSnapshot,
    ) -> FrozenRouteSnapshot:
        _ = self.registry_sha256
        settings = _validated_task_settings(task_execution, admission_snapshot)
        task_port_template = self._routes.get(task_execution.task_port_ref)
        if task_port_template is None:
            raise ProductionCompositionError("Task port has no management route")
        model_template = self._model_routes.get(settings.default_main_model_ref)
        if model_template is None:
            raise ProductionCompositionError(
                "admitted MainAgent model has no management route"
            )
        if (
            task_port_template.capability.tool_catalog_sha256
            != model_template.capability.tool_catalog_sha256
        ):
            raise ProductionCompositionError(
                "Task-port capability and model route name different tool catalogs"
            )
        materialized = model_template.materialize_for_task_settings(
            settings_revision=settings.settings_revision,
            admission_task_settings_sha256=settings.snapshot_sha256,
            reasoning_option_ref=settings.default_reasoning_option_ref,
            configured_target_context_tokens=(
                settings.compression_target_tokens
            ),
        )
        return self._validate_route(
            materialized.model_copy(update={"capability": task_port_template.capability})
        )

    def freeze_route(
        self,
        *,
        task_execution,
        plan_revision,
        active_plan_item_id: str,
        admission_snapshot: AdmissionSnapshot | None = None,
    ) -> FrozenRouteSnapshot:
        _ = self.registry_sha256
        if (
            task_execution.execution_id != plan_revision.task_execution_id
            or task_execution.current_plan_revision_id != plan_revision.plan_revision_id
            or active_plan_item_id not in {item.item_id for item in plan_revision.items}
        ):
            raise ProductionCompositionError("route request is outside the Plan fence")
        if admission_snapshot is None:
            route = self._routes.get(task_execution.task_port_ref)
            if (
                route is None
                or route.admission_task_settings_sha256
                != task_execution.admission_task_settings_sha256
            ):
                raise ProductionCompositionError(
                    "route request lacks its durable admission settings authority"
                )
            return route
        return self.materialize_task_route(
            task_execution=task_execution,
            admission_snapshot=admission_snapshot,
        )


class ManagementContextPolicyRegistry:
    """Sealed management-time prompt/schema/reserve policy by Task port."""

    __slots__ = ("_policies", "_registry_sha256", "_sealed")

    @staticmethod
    def _validate_policy(policy: object) -> StepProjectionPolicyBaseline:
        if type(policy) is not StepProjectionPolicyBaseline:
            raise ProductionCompositionError("context policy has a foreign type")
        if _is_runtime_accepted_contract(policy):
            return policy
        try:
            validated = StepProjectionPolicyBaseline.model_validate_json(
                canonical_json_bytes(policy)
            )
        except (TypeError, ValueError) as exc:
            raise ProductionCompositionError(
                "context policy registry contains an invalid policy contract"
            ) from exc
        if validated != policy:
            raise ProductionCompositionError(
                "context policy registry policy is not canonical"
            )
        return policy

    def __init__(
        self,
        policies: Mapping[str, StepProjectionPolicyBaseline],
    ) -> None:
        if type(policies) is not dict or not policies:
            raise ProductionCompositionError("context policy registry is empty")
        self._sealed = False
        normalized: dict[str, StepProjectionPolicyBaseline] = {}
        for task_port_ref, policy in policies.items():
            if not isinstance(task_port_ref, str) or not task_port_ref:
                raise ProductionCompositionError("context policy key is invalid")
            normalized[task_port_ref] = self._validate_policy(policy)
        self._policies = MappingProxyType(normalized)
        self._registry_sha256 = self._current_registry_sha256()
        self._sealed = True

    def _current_registry_sha256(self) -> str:
        return canonical_sha256(
            {
                key: self._policies[key].model_dump(mode="json")
                for key in sorted(self._policies)
            }
        )

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProductionCompositionError("context policy registry is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("context policy registry cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("context policy registry cannot be copied")

    def __reduce__(self):
        raise TypeError("context policy registry cannot be serialized")

    @property
    def registry_sha256(self) -> str:
        return self._registry_sha256

    @property
    def settings_revisions(self) -> frozenset[int]:
        _ = self.registry_sha256
        return frozenset(policy.settings_revision for policy in self._policies.values())

    def resolve(self, task_port_ref: str) -> StepProjectionPolicyBaseline:
        _ = self.registry_sha256
        policy = self._policies.get(task_port_ref)
        if policy is None:
            raise ProductionCompositionError("Task port has no context policy")
        return policy

    def materialize_task_policy(
        self,
        *,
        task_execution: TaskExecution,
        admission_snapshot: AdmissionSnapshot,
    ) -> StepProjectionPolicyBaseline:
        settings = _validated_task_settings(task_execution, admission_snapshot)
        template = self.resolve(task_execution.task_port_ref)
        values = {
            name: getattr(template, name)
            for name in type(template).model_fields
            if name not in {"schema_version", "baseline_sha256"}
        }
        values.update(
            {
                "settings_revision": settings.settings_revision,
                "admission_task_settings_sha256": settings.snapshot_sha256,
            }
        )
        return StepProjectionPolicyBaseline.create(**values)


class _AuthorityCut(tuple):
    __slots__ = ()

    @property
    def view(self):
        return self[0]

    @property
    def domain(self):
        return self[1]

    @property
    def admission(self):
        return self[2]

    @property
    def checkpoint(self):
        return self[3]


@dataclass(frozen=True)
class _SemanticCutMaterial:
    admission: AdmissionSnapshot
    state: Any
    plan: Any
    route: FrozenRouteSnapshot
    policy: StepProjectionPolicyBaseline
    current_checkpoint_payload: SemanticCheckpointPayload | None
    measurement_snapshot: ContextAuthoritySnapshot


@dataclass(frozen=True, slots=True)
class _LiveSemanticCutMaterial:
    observed_head_sequence: int
    observed_head_transaction_sha256: str
    material: _SemanticCutMaterial


@dataclass(frozen=True, slots=True)
class _LiveContextAuthority:
    observed_head_sequence: int
    observed_head_transaction_sha256: str
    snapshot: ContextAuthoritySnapshot


@dataclass(frozen=True, slots=True)
class _LiveAtomicExchanges:
    observed_sequence: int
    latest: tuple[tuple[str, Any, Any, Any], ...]
    exchanges: tuple[tuple[str, AtomicContextExchange], ...]


@dataclass(frozen=True, slots=True)
class _LiveChildAssignments:
    observed_sequence: int
    latest: tuple[tuple[str, int, ChildAssignment], ...]
    contexts: tuple[ChildAssignmentContext, ...]


@dataclass(frozen=True, slots=True)
class _LiveChildResults:
    observed_sequence: int
    results: tuple[tuple[str, Any, ChildResultRecord, PendingChildResultContext], ...]
    consumed: frozenset[str]
    pending: tuple[PendingChildResultContext, ...]
    all_results: tuple[PendingChildResultContext, ...]


@dataclass(frozen=True, slots=True)
class _LiveProviderExchanges:
    observed_sequence: int
    prepared: tuple[tuple[str, Any], ...]
    exchanges: tuple[tuple[str, AtomicContextExchange], ...]


@dataclass(frozen=True, slots=True)
class _LiveB05ContextIndex:
    observed_sequence: int
    latest_plan: Any | None
    intents: tuple[Any, ...]
    projections: tuple[Any, ...]
    open_prepared: tuple[Any, ...]
    resolutions: tuple[tuple[int, int, ConsultationResolutionEventData], ...]


class CanonicalContextAuthority:
    """Rebuild B07 authority only from one stable canonical durable cut."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        lifecycle: LifecycleController,
        admission: AdmissionController,
        b05_codec: B05EventCodec,
        b06_codec: B06EventCodec,
        budget_projector: BudgetLedgerProjector,
        route_registry: ManagementRouteRegistry,
        policy_registry: ManagementContextPolicyRegistry,
        tool_registry: UnifiedToolRegistry,
        projector_registry: OutputProjectorRegistry,
    ) -> None:
        self._task_store = task_store
        self._lifecycle = lifecycle
        self._admission = admission
        self._b05_codec = b05_codec
        self._b06_codec = b06_codec
        self._budget_projector = budget_projector
        self._route_registry = route_registry
        self._policy_registry = policy_registry
        self._tool_registry = tool_registry
        self._projector_registry = projector_registry
        self._production_composition: object | None = None
        self._compaction_provider: Any | None = None

    def _bind_compaction_provider(self, provider: object) -> None:
        if (
            self._compaction_provider is not None
            or not callable(getattr(provider, "compact_context_inline", None))
            or not callable(
                getattr(provider, "consume_context_compaction_terminal", None)
            )
        ):
            raise ContextAuthorityError(
                "context compaction provider binding is invalid"
            )
        self._compaction_provider = provider

    def _unbind_compaction_provider(self, provider: object) -> None:
        if self._compaction_provider is not provider:
            raise ContextAuthorityError(
                "context compaction provider binding changed"
            )
        self._compaction_provider = None

    def _same_head(self, execution_id: str) -> tuple[Any, DomainEventView]:
        for _attempt in range(4):
            view = self._lifecycle.read_lifecycle_view(execution_id)
            domain = self._lifecycle.read_domain_events(
                execution_id,
                event_types=None,
            )
            if (
                domain.head_sequence == view.head_sequence
                and domain.head_transaction_sha256 == view.head_transaction_sha256
                and domain.generation == view.generation
            ):
                return view, domain
        raise ContextAuthorityError("canonical lifecycle/domain head did not stabilize")

    def _cut(self, execution_id: str) -> _AuthorityCut:
        view, domain = self._same_head(execution_id)
        admission = self._admission.read_admission_snapshot(execution_id)
        checkpoint = self._task_store.load_checkpoint(execution_id)
        registry_fence = (
            self._route_registry.registry_sha256,
            self._policy_registry.registry_sha256,
            self._tool_registry.management_snapshot.registry_sha256,
            self._projector_registry.registry_sha256,
        )
        return _AuthorityCut((view, domain, admission, checkpoint, registry_fence))

    @staticmethod
    def _domain_prefix(
        domain: DomainEventView,
        *,
        through_sequence: int,
        head_transaction_sha256: str,
        generation: int,
    ) -> DomainEventView:
        end = len(domain.events)
        while (
            end > 0
            and domain.events[end - 1].transaction_sequence > through_sequence
        ):
            end -= 1
        return DomainEventView.model_construct(
            execution_id=domain.execution_id,
            head_sequence=through_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
            events=domain.events[:end],
        )

    @staticmethod
    def _verified_b05_prefix(state, *, through_sequence: int):
        end = len(state.decoded_events)
        while (
            end > 0
            and state.decoded_events[end - 1].record.transaction_sequence
            > through_sequence
        ):
            end -= 1
        if end == 0:
            return type(state).model_construct(
                execution_id=state.execution_id,
                aggregate_revision=0,
                head_event_sha256=None,
                main_agent_owner_sha256=None,
                generation=0,
                decoded_events=(),
            )
        decoded = state.decoded_events[:end]
        envelope = decoded[-1].envelope
        return type(state).model_construct(
            execution_id=state.execution_id,
            aggregate_revision=envelope.aggregate_revision,
            head_event_sha256=envelope.event_sha256,
            main_agent_owner_sha256=envelope.basis.main_agent_owner_sha256,
            generation=envelope.basis.generation,
            decoded_events=decoded,
        )

    def _build_semantic_material_from_cut(
        self,
        cut: _AuthorityCut,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent,
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None,
    ) -> _SemanticCutMaterial:
        """Derive checkpoint input and its exact measurement view from one cut."""

        view = cut.view
        admission: AdmissionSnapshot | None = cut.admission
        if (
            admission is None
            or view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or view.current_session is None
        ):
            raise ContextAuthorityError("active Admission/Session authority is absent")
        state = self._b05_codec.fold_read_stream(
            self._lifecycle,
            cut.domain,
        )
        b05_index = self._b05_context_index(state)
        if b05_index.latest_plan is None:
            raise ContextAuthorityError("B05 has no current Plan authority")
        plan = require_autonomous_loop_plan(b05_index.latest_plan)
        active = next(
            (item for item in plan.items if item.item_id == active_plan_item_id),
            None,
        )
        if (
            active is None
            or active.state is not PlanItemState.ACTIVE
            or active.tool_disclosure_intent is not tool_disclosure_intent
            or plan.plan_revision_id != view.task_execution.current_plan_revision_id
            or plan.generation_fence != view.generation
            or admission.request_sha256 != canonical_sha256(admission.request)
        ):
            raise ContextAuthorityError("active Plan/Admission authority is stale")
        route = self._route_registry.freeze_route(
            task_execution=view.task_execution,
            plan_revision=plan,
            active_plan_item_id=active_plan_item_id,
            admission_snapshot=admission,
        )
        policy = self._policy_registry.materialize_task_policy(
            task_execution=view.task_execution,
            admission_snapshot=admission,
        )
        if (
            route.settings_revision != policy.settings_revision
            or route.admission_task_settings_sha256
            != policy.admission_task_settings_sha256
        ):
            raise ContextAuthorityError(
                "route and context policy Task settings authority differs"
            )
        tool_authority = self._freeze_tool_authority(
            view=view,
            route=route,
            policy=policy,
            step_id=step_id,
            tool_disclosure_intent=tool_disclosure_intent,
            disclosed_at_unix_ms=plan.committed_at_unix_ms,
        )

        checkpoint_payload: SemanticCheckpointPayload | None = None
        checkpoint = cut.checkpoint
        if checkpoint is not None:
            checkpoint_payload = validate_semantic_checkpoint_record(
                checkpoint,
                execution_id=view.execution_id,
            )
        applicable_checkpoint = checkpoint
        if checkpoint_payload is not None and (
            checkpoint.generation != view.generation
            or checkpoint_payload.state.context_revision != policy.context_revision
        ):
            applicable_checkpoint = None
        current_compaction_revision = (
            0
            if applicable_checkpoint is None or checkpoint_payload is None
            else checkpoint_payload.state.checkpoint_revision
        )

        _budget_fold, budget = _read_budget_projection(
            self._lifecycle,
            self._b06_codec,
            self._budget_projector,
            cut.domain,
        )
        if (
            budget.envelope is None
            or budget.envelope.policy.settings_revision != policy.settings_revision
            or budget.envelope.policy.admission_task_settings_sha256
            != policy.admission_task_settings_sha256
        ):
            raise ContextAuthorityError("B06 budget policy is absent or drifted")
        budget_projection = self._budget_projection(budget)
        exchanges = self._atomic_exchanges(
            cut.domain,
            through_sequence=view.head_sequence,
            execution_id=view.execution_id,
            generation=view.generation,
            management_registry_sha256=(
                self._tool_registry.management_snapshot.registry_sha256
            ),
        )
        exchanges = (*exchanges, *self._provider_exchanges(state))
        pending_child_results = self._pending_child_results(
            cut.domain,
            through_sequence=view.head_sequence,
            execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
        )
        current_child_results = self._pending_child_results(
            cut.domain,
            through_sequence=view.head_sequence,
            execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            include_consumed=True,
        )
        child_assignments = self._child_assignments(
            cut.domain,
            through_sequence=view.head_sequence,
            execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
        )
        artifact_refs: dict[tuple[str, str], ArtifactRef] = {}
        provenance_refs: dict[str, ProvenanceRef] = {}
        for exchange in exchanges:
            for artifact in exchange.artifact_refs:
                key = (artifact.artifact_ref, artifact.sha256)
                if artifact_refs.setdefault(key, artifact) != artifact:
                    raise ContextAuthorityError("context artifact metadata conflicts")
            for provenance in exchange.provenance_refs:
                provenance_refs[provenance.provenance_ref] = provenance
        for pending in pending_child_results:
            for artifact in pending.summary.artifact_refs:
                key = (artifact.artifact_ref, artifact.sha256)
                if artifact_refs.setdefault(key, artifact) != artifact:
                    raise ContextAuthorityError("context artifact metadata conflicts")
            for provenance in pending.summary.provenance_refs:
                provenance_refs[provenance.provenance_ref] = provenance
        for child in current_child_results:
            for artifact in child.summary.artifact_refs:
                key = (artifact.artifact_ref, artifact.sha256)
                if artifact_refs.setdefault(key, artifact) != artifact:
                    raise ContextAuthorityError("context artifact metadata conflicts")
            for provenance in child.summary.provenance_refs:
                provenance_refs[provenance.provenance_ref] = provenance
        ordered_artifacts = tuple(artifact_refs[key] for key in sorted(artifact_refs))
        ordered_provenance = tuple(
            provenance_refs[key] for key in sorted(provenance_refs)
        )
        resolution = next(
            (
                item for resumed, _sequence, item in reversed(b05_index.resolutions)
                if resumed == view.generation
            ),
            None,
        )
        session = view.current_session
        assert session.lease_id is not None
        assert session.lease_deadline_unix_ms is not None
        policy_json = policy.model_dump(mode="json")
        snapshot = ContextAuthoritySnapshot(
            source_authority_ref=CONTEXT_AUTHORITY_REF,
            execution_id=view.execution_id,
            generation=view.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            session_id=session.session_id,
            lease_id=session.lease_id,
            lease_deadline_unix_ms=session.lease_deadline_unix_ms,
            admission_request_sha256=admission.request_sha256,
            latest_plan=plan,
            active_plan_item_id=active_plan_item_id,
            authenticated_beichen_consultation_allowed=(
                view.task_execution.origin.origin_kind is TaskOriginKind.BEICHEN
                and view.task_execution.origin.beichen_consultation_allowed
            ),
            route=route,
            settings_revision=policy.settings_revision,
            tool_policy_ref=policy.tool_policy_ref,
            tool_policy_sha256=policy.tool_policy_sha256,
            projector_registry_sha256=self._projector_registry.registry_sha256,
            system_policy=TrustedPromptFragment(
                fragment_ref=policy.system_policy_ref,
                content=policy_json["system_policy_content"],
                content_sha256=policy.system_policy_sha256,
            ),
            task_policy=TrustedPromptFragment(
                fragment_ref=policy.task_policy_ref,
                content=policy_json["task_policy_content"],
                content_sha256=policy.task_policy_sha256,
            ),
            output_schema_ref=policy.output_schema_ref,
            output_schema_sha256=policy.output_schema_sha256,
            projection_schema_ref=policy.projection_schema_ref,
            projection_schema_sha256=policy.projection_schema_sha256,
            registered_projection_ref=policy.registered_projection_ref,
            registered_projection_schema_sha256=(
                policy.registered_projection_schema_sha256
            ),
            context_projection_ref=policy.context_projection_ref,
            context_projection_schema_sha256=policy.context_projection_schema_sha256,
            context_revision=policy.context_revision,
            compaction_revision=current_compaction_revision,
            semantic_checkpoint=applicable_checkpoint,
            atomic_exchanges=exchanges,
            protected_provider_exchange_ids=self._protected_provider_exchange_ids(
                state, exchanges,
            ),
            pending_child_results=pending_child_results,
            child_assignments=child_assignments,
            artifact_refs=ordered_artifacts,
            provenance_refs=ordered_provenance,
            budget_projection=budget_projection,
            scoped_consultation_resolution=resolution,
            tool_authority=tool_authority,
            child_allocation_guidance=child_allocation_guidance,
        )
        return _SemanticCutMaterial(
            admission=admission,
            state=state,
            plan=plan,
            route=route,
            policy=policy,
            current_checkpoint_payload=(
                checkpoint_payload if applicable_checkpoint is not None else None
            ),
            measurement_snapshot=snapshot,
        )

    @staticmethod
    def _checkpoint_lineage(checkpoint) -> tuple[object, ...] | None:
        if checkpoint is None:
            return None
        return (
            checkpoint.ledger_id,
            checkpoint.sequence,
            checkpoint.transaction_sha256,
            checkpoint.generation,
            checkpoint.checkpoint_kind,
            checkpoint.payload_sha256,
            checkpoint.created_at_unix_ms,
            tuple(
                (item.artifact_ref, item.sha256, item.media_type, item.size_bytes)
                for item in checkpoint.artifact_refs
            ),
        )

    @staticmethod
    def _child_guidance_lineage(
        guidance: ModelSafeChildAllocationGuidance | None,
    ) -> tuple[object, ...] | None:
        if guidance is None:
            return None
        tranche = guidance.exact_requested_tranche
        return (
            guidance.available_reusable_slots,
            guidance.maximum_allocations_this_step,
            tuple(
                (item.candidate_ref, item.objective_sha256)
                for item in guidance.candidates
            ),
            guidance.proposed_model_option_refs,
            guidance.permitted_capability_refs,
            tuple(
                (field, getattr(tranche, field))
                for field in tranche.model_fields
            ),
        )

    def _semantic_material_from_cut(
        self,
        cut: _AuthorityCut,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent,
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None,
    ) -> _SemanticCutMaterial:
        """Advance current semantic material without replaying an unchanged prefix."""

        view = cut.view
        admission = cut.admission
        session = view.current_session
        if (
            admission is None
            or view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or session is None
            or session.lease_id is None
            or session.lease_deadline_unix_ms is None
        ):
            raise ContextAuthorityError("active Admission/Session authority is absent")
        lineage = (
            view.generation,
            admission.request_sha256,
            admission.task_settings_snapshot.snapshot_sha256,
            self._checkpoint_lineage(cut.checkpoint),
            *cut[4],
            active_plan_item_id,
            step_id,
            tool_disclosure_intent.value,
            self._child_guidance_lineage(child_allocation_guidance),
        )

        def build(previous: object | None) -> _LiveSemanticCutMaterial:
            if type(previous) is _LiveSemanticCutMaterial:
                latest_domain_sequence = (
                    0 if not cut.domain.events
                    else cut.domain.events[-1].transaction_sequence
                )
                snapshot = previous.material.measurement_snapshot
                if (
                    latest_domain_sequence <= previous.observed_head_sequence
                    and snapshot.generation == view.generation
                    and snapshot.latest_plan.plan_revision_id
                    == view.task_execution.current_plan_revision_id
                    and snapshot.session_id == session.session_id
                    and snapshot.lease_id == session.lease_id
                ):
                    rebound_snapshot = ContextAuthoritySnapshot.model_construct(
                        **{
                            **snapshot.__dict__,
                            "b04_head_sequence": view.head_sequence,
                            "b04_head_transaction_sha256": (
                                view.head_transaction_sha256
                            ),
                            "lease_deadline_unix_ms": (
                                session.lease_deadline_unix_ms
                            ),
                        }
                    )
                    return _LiveSemanticCutMaterial(
                        observed_head_sequence=view.head_sequence,
                        observed_head_transaction_sha256=(
                            view.head_transaction_sha256
                        ),
                        material=replace(
                            previous.material,
                            measurement_snapshot=rebound_snapshot,
                        ),
                    )
            return _LiveSemanticCutMaterial(
                observed_head_sequence=view.head_sequence,
                observed_head_transaction_sha256=view.head_transaction_sha256,
                material=self._build_semantic_material_from_cut(
                    cut,
                    active_plan_item_id=active_plan_item_id,
                    step_id=step_id,
                    tool_disclosure_intent=tool_disclosure_intent,
                    child_allocation_guidance=child_allocation_guidance,
                ),
            )

        projected = self._project_current_value(
            view.execution_id,
            "composition.semantic-cut-material.v2",
            lineage,
            head_sequence=view.head_sequence,
            head_transaction_sha256=view.head_transaction_sha256,
            builder=build,
        )
        if type(projected) is not _LiveSemanticCutMaterial:
            raise ContextAuthorityError("live semantic material has a foreign type")
        return projected.material

    def _freeze_tool_authority(
        self,
        *,
        view,
        route: FrozenRouteSnapshot,
        policy: StepProjectionPolicyBaseline,
        step_id: str,
        disclosed_at_unix_ms: int,
        tool_disclosure_intent: StepToolDisclosureIntent = (
            StepToolDisclosureIntent.GENERIC
        ),
    ) -> FrozenStepToolAuthority:
        if type(tool_disclosure_intent) is not StepToolDisclosureIntent:
            raise ContextAuthorityError(
                "Step tool disclosure intent must be controller-typed"
            )
        snapshot = self._tool_registry.management_snapshot
        registered = {item.descriptor_ref: item for item in snapshot.descriptors}
        allowed_refs = tuple(sorted(route.capability.allowed_tool_refs))
        if (
            route.capability.tool_catalog_sha256 != snapshot.registry_sha256
            or any(ref not in registered for ref in allowed_refs)
        ):
            raise ContextAuthorityError(
                "route allowed a descriptor outside the sealed management registry"
            )
        selected = tuple(registered[ref] for ref in allowed_refs)
        expected_capability_sha256 = task_port_tool_capability_sha256(
            task_port_ref=view.task_execution.task_port_ref,
            management_registry_sha256=snapshot.registry_sha256,
            descriptors=selected,
        )
        if (
            route.capability.capability_envelope_sha256
            != expected_capability_sha256
        ):
            raise ContextAuthorityError(
                "route tool capability differs from its Task-port management authority"
            )
        try:
            disclosed_refs = controller_step_disclosure_refs(
                allowed_descriptor_refs=allowed_refs,
                disclosure_intent=tool_disclosure_intent.value,
            )
        except ToolEnvelopeViolation as error:
            raise ContextAuthorityError(
                "controller Step disclosure is outside the frozen Task capability"
            ) from error
        capabilities = tuple(
            sorted(
                {
                    capability
                    for descriptor in selected
                    for capability in descriptor.required_capability_refs
                }
            )
        )
        permissions = tuple(
            sorted(
                {
                    permission
                    for descriptor in selected
                    for permission in descriptor.security.permission_refs
                }
            )
        )
        envelope_key = (
            view.generation,
            snapshot.registry_sha256,
            allowed_refs,
            capabilities,
            permissions,
            policy.tool_policy_ref,
            view.task_execution.created_at_unix_ms,
        )
        def build_catalog() -> _AcceptedTaskToolCatalog:
            task_envelope = self._tool_registry.freeze_task_envelope(
                TaskToolEnvelopeRequest(
                    created_by_controller=True,
                    execution_id=view.execution_id,
                    generation=view.generation,
                    management_registry_sha256=snapshot.registry_sha256,
                    allowed_tool_refs=allowed_refs,
                    allowed_capability_refs=capabilities,
                    allowed_permission_refs=permissions,
                    policy_ref=policy.tool_policy_ref,
                    frozen_at_unix_ms=view.task_execution.created_at_unix_ms,
                )
            )
            encoded = canonical_json_bytes(task_envelope)
            artifact = self._task_store.put_artifact(
                view.execution_id,
                encoded,
                media_type=TASK_TOOL_CATALOG_MEDIA_TYPE,
            )
            if (
                artifact.artifact_ref != f"artifact:{artifact.sha256}"
                or artifact.sha256 != hashlib.sha256(encoded).hexdigest()
                or artifact.size_bytes != len(encoded)
                or artifact.media_type != TASK_TOOL_CATALOG_MEDIA_TYPE
            ):
                raise ContextAuthorityError(
                    "frozen Task tool catalog disagrees with its B03 artifact"
                )
            return _AcceptedTaskToolCatalog(task_envelope, artifact)

        catalog_cell = self._cached_live_value(
            view.execution_id,
            namespace="tool-authority.task-envelope.v2",
            key="current",
            builder=_AcceptedTaskToolCatalogCell,
        )
        if type(catalog_cell) is not _AcceptedTaskToolCatalogCell:
            raise ContextAuthorityError("Task tool catalog cache contains a foreign value")
        catalog = catalog_cell.resolve(
            key=envelope_key,
            artifact=None,
            builder=build_catalog,
        )
        envelope = catalog.envelope
        disclosure = self._tool_registry.disclose_step_tools(
            envelope=envelope,
            step_id=step_id,
            descriptor_refs=disclosed_refs,
            policy_receipt_ref=_stable_ref(
                "step-tool-disclosure",
                policy.tool_policy_sha256,
                step_id,
                tool_disclosure_intent.value,
                view.generation,
            ),
            disclosed_at_unix_ms=disclosed_at_unix_ms,
        )
        return FrozenStepToolAuthority.from_runtime(
            task_envelope=envelope,
            step_disclosure=disclosure,
            catalog_artifact=catalog.artifact,
        )

    def _accept_runtime_tool_authority(
        self,
        authority: FrozenStepToolAuthority,
    ) -> FrozenStepToolAuthority:
        """Resolve a cold reference once before it enters live context projection."""

        if authority.runtime_envelope is not None:
            return authority
        try:
            if authority.schema_version == "2.0":
                catalog = authority.task_catalog_ref
                disclosure_ref = authority.step_disclosure_ref
                if catalog is None or disclosure_ref is None:
                    raise ValueError("referenced tool authority is incomplete")
                catalog_cell = self._cached_live_value(
                    authority.execution_id,
                    namespace="tool-authority.task-envelope.v2",
                    key="current",
                    builder=_AcceptedTaskToolCatalogCell,
                )
                if type(catalog_cell) is not _AcceptedTaskToolCatalogCell:
                    raise ValueError("Task tool catalog cache contains a foreign value")
                accepted_catalog = catalog_cell.resolve(
                    key=task_tool_catalog_cache_key(catalog),
                    artifact=catalog.catalog_artifact,
                    builder=lambda: _AcceptedTaskToolCatalog(
                        self._tool_registry.accept_referenced_task_envelope(
                            catalog,
                            self._task_store.read_artifact(
                                authority.execution_id,
                                catalog.catalog_artifact,
                            ),
                        ),
                        catalog.catalog_artifact,
                    ),
                )
                envelope = accepted_catalog.envelope
                disclosure = self._tool_registry.accept_referenced_step_disclosure(
                    envelope=envelope,
                    reference=disclosure_ref,
                )
            else:
                if authority.task_envelope is None or authority.step_disclosure is None:
                    raise ValueError("legacy tool authority is incomplete")
                envelope = TaskToolEnvelope.model_validate_json(
                    canonical_json_bytes(authority.task_envelope)
                )
                disclosure = StepToolDisclosure.model_validate_json(
                    canonical_json_bytes(authority.step_disclosure)
                )
            authority.bind_runtime_authority(envelope, disclosure)
            return authority
        except (TypeError, ValueError, ToolEnvelopeViolation) as error:
            raise ContextAuthorityError(
                "durable Step tool authority could not be accepted"
            ) from error

    def _prepare_intent_from_cut(
        self,
        cut: _AuthorityCut,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent,
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None,
    ) -> StepProjectionIntentEventData:
        view = cut.view
        material = self._semantic_material_from_cut(
            cut,
            active_plan_item_id=active_plan_item_id,
            step_id=step_id,
            tool_disclosure_intent=tool_disclosure_intent,
            child_allocation_guidance=child_allocation_guidance,
        )
        admission = material.admission
        plan = material.plan
        route = material.route
        policy = material.policy
        session = view.current_session
        assert session is not None
        assert session.lease_id is not None
        assert session.lease_deadline_unix_ms is not None
        tool_authority = material.measurement_snapshot.tool_authority
        if tool_authority is None:
            raise ContextAuthorityError("Step projection lacks frozen tool authority")
        values = {
            "authority_ref": "workbench:v2:step-projection-intent",
            "intent_ref": _stable_ref(
                "step-projection-intent",
                view.execution_id,
                view.generation,
                plan.plan_revision_id,
                active_plan_item_id,
                step_id,
            ),
            "execution_id": view.execution_id,
            "generation": view.generation,
            "source_b04_head_sequence": view.head_sequence,
            "source_b04_head_transaction_sha256": view.head_transaction_sha256,
            "session_id": session.session_id,
            "lease_id": session.lease_id,
            "lease_deadline_unix_ms": session.lease_deadline_unix_ms,
            "admission_request_sha256": admission.request_sha256,
            "plan_revision_id": plan.plan_revision_id,
            "plan_revision": plan.revision,
            "plan_sha256": canonical_sha256(plan),
            "goal_sha256": plan.goal_sha256,
            "acceptance_contract_sha256": plan.acceptance_contract_sha256,
            "active_plan_item_id": active_plan_item_id,
            "step_id": step_id,
            "tool_disclosure_intent": tool_disclosure_intent,
            "child_allocation_guidance": child_allocation_guidance,
            "compaction_revision": (
                material.measurement_snapshot.compaction_revision
            ),
            "route": route,
            "policy": policy,
            "tool_authority": tool_authority,
            "route_registry_sha256": self._route_registry.registry_sha256,
            "policy_registry_sha256": self._policy_registry.registry_sha256,
            "management_tool_registry_sha256": (
                self._tool_registry.management_snapshot.registry_sha256
            ),
            "projector_registry_sha256": self._projector_registry.registry_sha256,
        }
        return StepProjectionIntentEventData.create(**values)

    def _lease_only_cut_successor(
        self,
        before: _AuthorityCut,
        after: _AuthorityCut,
        *,
        expected_checkpoint: object,
    ) -> bool:
        return bool(
            after.admission == before.admission
            and after[4] == before[4]
            and after.checkpoint == expected_checkpoint
            and _verify_lease_renewal_suffix(
                self._lifecycle,
                execution_id=before.view.execution_id,
                predecessor_sequence=before.view.head_sequence,
                predecessor_sha256=before.view.head_transaction_sha256,
                successor=after.view,
            )
        )

    @staticmethod
    def _log_step_intent_cut_conflict(
        before: _AuthorityCut,
        after: _AuthorityCut,
        *,
        component_ready: bool,
    ) -> None:
        changed_fields = tuple(
            name for name, previous, current in zip(
                ("view", "domain", "admission", "checkpoint", "registries"),
                before, after, strict=True,
            ) if previous != current
        )
        _LOG.warning(
            "Step intent freeze rejected cut_changed=%s component_ready=%s "
            "changed_fields=%s source_sequence=%d observed_sequence=%d "
            "source_generation=%d observed_generation=%d",
            before != after, component_ready, changed_fields,
            before.view.head_sequence, after.view.head_sequence,
            before.view.generation, after.view.generation,
        )

    def _ensure_compaction_for_cut(
        self,
        cut: _AuthorityCut,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent,
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None,
    ) -> _AuthorityCut:
        material = self._semantic_material_from_cut(
            cut,
            active_plan_item_id=active_plan_item_id,
            step_id=step_id,
            tool_disclosure_intent=tool_disclosure_intent,
            child_allocation_guidance=child_allocation_guidance,
        )
        limit, complete_tokens, source_context_utf8 = measure_complete_context_projection(
            admission=material.admission,
            facts=material.measurement_snapshot,
            artifact_store=self._task_store,
            include_compaction_source=False,
        )
        measured_cut = self._cut(cut.view.execution_id)
        if not self._lease_only_cut_successor(
            cut, measured_cut, expected_checkpoint=cut.checkpoint,
        ):
            self._log_step_intent_cut_conflict(
                cut, measured_cut,
                component_ready=_production_component_ready(
                    self, role="context_authority", reader=self._lifecycle,
                ),
            )
            raise ContextAuthorityError("authority changed while measuring Step context")
        current = material.measurement_snapshot.semantic_checkpoint
        current_payload = material.current_checkpoint_payload
        if (
            current_payload is not None
            and current_payload.state.pending_transport_step_id is not None
        ):
            provider = self._compaction_provider
            if provider is None:
                raise ContextAuthorityError(
                    "context compaction provider is not active"
                )
            provider.consume_context_compaction_terminal(
                execution_id=material.measurement_snapshot.execution_id,
                transport_step_id=(
                    current_payload.state.pending_transport_step_id
                ),
            )
            checkpoint = measured_cut.checkpoint
            assert checkpoint is not None
            cleared = SemanticCheckpointBuilder(
                store=self._task_store,
            ).mark_transport_released(
                material.measurement_snapshot.execution_id,
                expected_checkpoint=checkpoint,
            )
            released_cut = self._cut(cut.view.execution_id)
            if released_cut.checkpoint != cleared:
                raise ContextAuthorityError(
                    "authority changed while releasing context compaction"
                )
            measured_cut = released_cut
            material = self._semantic_material_from_cut(
                measured_cut,
                active_plan_item_id=active_plan_item_id,
                step_id=step_id,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
            current = material.measurement_snapshot.semantic_checkpoint
        checkpoint_covers_semantic_head = bool(
            current is not None
            and _verify_lease_renewal_suffix(
                self._lifecycle,
                execution_id=measured_cut.view.execution_id,
                predecessor_sequence=current.sequence,
                predecessor_sha256=current.transaction_sha256,
                successor=measured_cut.view,
            )
        )
        if (
            complete_tokens < limit.compaction_trigger_tokens
            or checkpoint_covers_semantic_head
        ):
            return measured_cut
        if measured_cut != cut:
            material = self._semantic_material_from_cut(
                measured_cut,
                active_plan_item_id=active_plan_item_id,
                step_id=step_id,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
            limit, complete_tokens, source_context_utf8 = (
                measure_complete_context_projection(
                    admission=material.admission,
                    facts=material.measurement_snapshot,
                    artifact_store=self._task_store,
                    include_compaction_source=False,
                )
            )
            if complete_tokens < limit.compaction_trigger_tokens:
                return measured_cut
        provider = self._compaction_provider
        if provider is None:
            raise ContextAuthorityError(
                "context compaction provider is not active"
            )
        current_payload = material.current_checkpoint_payload
        checkpoint_revision = (
            1
            if current_payload is None
            else current_payload.state.checkpoint_revision + 1
        )
        # The normal Step path measures the input but never builds a second
        # business-history serialization unless compaction is actually due.
        _limit, _tokens, source_context_utf8 = measure_complete_context_projection(
            admission=material.admission,
            facts=material.measurement_snapshot,
            artifact_store=self._task_store,
        )
        compaction_result = provider.compact_context_inline(
            execution_id=material.measurement_snapshot.execution_id,
            generation=material.measurement_snapshot.generation,
            route=material.route,
            source_context_utf8=source_context_utf8,
            checkpoint_revision=checkpoint_revision,
        )
        if type(compaction_result) is not ContextCompactionResult:
            raise CompactionError("context compaction provider result is invalid")
        commit_cut = self._cut(cut.view.execution_id)
        if not self._lease_only_cut_successor(
            measured_cut,
            commit_cut,
            expected_checkpoint=measured_cut.checkpoint,
        ):
            provider.consume_context_compaction_terminal(
                execution_id=material.measurement_snapshot.execution_id,
                transport_step_id=compaction_result.transport_step_id,
            )
            raise CompactionError(
                "authority changed while the model rewrote context"
            )
        if commit_cut != measured_cut:
            material = self._semantic_material_from_cut(
                commit_cut,
                active_plan_item_id=active_plan_item_id,
                step_id=step_id,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
        checkpoint = commit_cut.checkpoint
        facts = RollingCompactionFacts(
            execution_id=material.measurement_snapshot.execution_id,
            generation=material.measurement_snapshot.generation,
            b04_head_sequence=material.measurement_snapshot.b04_head_sequence,
            b04_head_transaction_sha256=(
                material.measurement_snapshot.b04_head_transaction_sha256
            ),
            context_revision=material.policy.context_revision,
            checkpoint_revision=checkpoint_revision,
            previous_checkpoint_sha256=(
                None if checkpoint is None else checkpoint.payload_sha256
            ),
        )
        try:
            rebuilt = SemanticCheckpointBuilder(
                store=self._task_store,
            ).persist(
                facts,
                rolling_note=compaction_result.rolling_note,
                pending_transport_step_id=compaction_result.transport_step_id,
            )
        except LedgerConflictError:
            provider.consume_context_compaction_terminal(
                execution_id=material.measurement_snapshot.execution_id,
                transport_step_id=compaction_result.transport_step_id,
            )
            raise
        provider.consume_context_compaction_terminal(
            execution_id=material.measurement_snapshot.execution_id,
            transport_step_id=compaction_result.transport_step_id,
        )
        rebuilt = SemanticCheckpointBuilder(
            store=self._task_store,
        ).mark_transport_released(
            material.measurement_snapshot.execution_id,
            expected_checkpoint=rebuilt,
        )
        refreshed = self._cut(cut.view.execution_id)
        if not self._lease_only_cut_successor(
            commit_cut, refreshed, expected_checkpoint=rebuilt,
        ):
            self._log_step_intent_cut_conflict(
                commit_cut, refreshed,
                component_ready=_production_component_ready(
                    self, role="context_authority", reader=self._lifecycle,
                ),
            )
            raise ContextAuthorityError(
                "authority changed while committing semantic checkpoint"
            )
        return refreshed

    def prepare_step_projection_intent(
        self,
        execution_id: str,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent = (
            StepToolDisclosureIntent.GENERIC
        ),
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None,
    ) -> StepProjectionIntentEventData:
        if type(tool_disclosure_intent) is not StepToolDisclosureIntent:
            raise ContextAuthorityError(
                "Step tool disclosure intent must be controller-typed"
            )
        if not _production_component_ready(
            self,
            role="context_authority",
            reader=self._lifecycle,
        ):
            raise ContextAuthorityError("canonical context composition is not active")
        current = self._cut(execution_id)
        for attempt in range(2):
            try:
                stable = self._ensure_compaction_for_cut(
                    current,
                    active_plan_item_id=active_plan_item_id,
                    step_id=step_id,
                    tool_disclosure_intent=tool_disclosure_intent,
                    child_allocation_guidance=child_allocation_guidance,
                )
            except ContextCompactionProviderError:
                raise
            except (CompactionError, LedgerConflictError):
                if attempt == 1:
                    raise
                current = self._cut(execution_id)
                continue
            candidate = self._prepare_intent_from_cut(
                stable,
                active_plan_item_id=active_plan_item_id,
                step_id=step_id,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
            after = self._cut(execution_id)
            component_ready = _production_component_ready(
                self,
                role="context_authority",
                reader=self._lifecycle,
            )
            if component_ready and self._lease_only_cut_successor(
                stable, after, expected_checkpoint=stable.checkpoint,
            ):
                return candidate
            if attempt == 1:
                break
            current = after
        self._log_step_intent_cut_conflict(
            stable, after, component_ready=component_ready,
        )
        raise ContextAuthorityError("authority changed while freezing Step intent")

    def verify_step_projection_intent(
        self,
        candidate: StepProjectionIntentEventData,
    ) -> bool:
        if type(candidate) is not StepProjectionIntentEventData:
            return False
        stage = "composition"
        observed_sequence = 0
        try:
            if not _production_component_ready(
                self, role="context_authority", reader=self._lifecycle,
            ):
                raise ContextAuthorityError("canonical composition is not active")
            current = self._cut(candidate.execution_id)
            observed_sequence = current.view.head_sequence
            stage = "durable_source"
            transactions = self._task_store.read_transactions(candidate.execution_id)
            sequence = candidate.source_b04_head_sequence
            if (
                sequence > len(transactions)
                or transactions[sequence - 1].sequence != sequence
                or transactions[sequence - 1].transaction_sha256
                != candidate.source_b04_head_transaction_sha256
                or transactions[sequence - 1].generation != candidate.generation
                or (current.checkpoint is not None and current.checkpoint.sequence > sequence)
            ):
                raise ContextAuthorityError("intent source is not its durable prefix")
            prefix = transactions[:sequence]
            # Reconstruct the original semantic cut; only the current write fence advances.
            source = _AuthorityCut((
                self._lifecycle._view_from_transactions(candidate.execution_id, prefix),
                self._lifecycle._domain_event_view_from_transactions(
                    candidate.execution_id, prefix, event_types=None,
                ),
                current.admission, current.checkpoint, current[4],
            ))
            stage = "source_renewal_suffix"
            if not self._lease_only_cut_successor(
                source, current, expected_checkpoint=source.checkpoint,
            ):
                raise ContextAuthorityError("intent source business authority changed")
            stage = "semantic_binding"
            expected = self._prepare_intent_from_cut(
                source,
                active_plan_item_id=candidate.active_plan_item_id,
                step_id=candidate.step_id,
                tool_disclosure_intent=candidate.tool_disclosure_intent,
                child_allocation_guidance=candidate.child_allocation_guidance,
            )
            if candidate != expected:
                raise ContextAuthorityError("intent differs from its source authority")
            stage = "verification_renewal_suffix"
            if not self._lease_only_cut_successor(
                current, self._cut(candidate.execution_id),
                expected_checkpoint=current.checkpoint,
            ) or not _production_component_ready(
                self, role="context_authority", reader=self._lifecycle,
            ):
                raise ContextAuthorityError("intent authority changed during verification")
            return True
        except Exception as error:
            _LOG.warning(
                "Step intent verification rejected stage=%s source_sequence=%d "
                "observed_sequence=%d source_generation=%d exception_type=%s",
                stage, candidate.source_b04_head_sequence, observed_sequence,
                candidate.generation, type(error).__name__,
            )
            return False

    @staticmethod
    def _budget_projection(state) -> dict[str, Any]:
        return {
            "mode": state.mode.value,
            "soft_remaining": state.soft_remaining.model_dump(mode="json"),
            "root_remaining": state.root_remaining.model_dump(mode="json"),
            "total_known_consumed": state.total_known_consumed.model_dump(mode="json"),
            "unknown_dimensions": list(state.root_remaining.unknown_dimensions()),
            "fuse_active": state.fuse is not None,
        }

    def _cached_live_value(
        self,
        execution_id: str,
        *,
        namespace: str,
        key: tuple[object, ...],
        builder,
    ):
        """Reuse an epoch-owned immutable derivation when the store supports it."""

        cached = getattr(self._task_store, "_cached_live_value", None)
        if not callable(cached):
            return builder()
        return cached(execution_id, namespace, key, builder, immutable=True)

    def _project_current_value(
        self,
        execution_id: str,
        namespace: str,
        lineage: object,
        *,
        head_sequence: int,
        head_transaction_sha256: str,
        builder,
    ):
        project = getattr(self._lifecycle, "_project_live_value", None)
        if not callable(project):
            project = getattr(self._task_store, "_project_live_value", None)
        if not callable(project):
            return builder(None)
        return project(
            execution_id,
            namespace,
            lineage,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            builder=builder,
        )

    def _read_provider_projection_bundle(
        self,
        *,
        prepared,
        cursor,
    ):
        """Read one accepted Provider result once per live epoch.

        The key is the durable Provider outcome binding, rather than the current
        task head.  Subsequent lease, Child, or budget facts cannot alter an
        already accepted content-addressed Provider result.
        """

        from .provider_runtime import read_provider_projection_bundle

        execution_id = prepared.activation.execution_id
        key = (
            prepared.step.step_id,
            prepared.frozen_snapshot_sha256,
            prepared.provider_request_sha256,
            cursor.attempt_id,
            cursor.receipt_ref,
            cursor.result_sha256,
        )

        def build():
            subject_sha256 = _provider_projection_probe_subject(
                step_id=prepared.step.step_id,
                attempt_id=cursor.attempt_id,
            )
            if subject_sha256 is not None:
                with probe_subject(subject_sha256), probe_operation(
                    "composition.provider-bundle"
                ):
                    return read_provider_projection_bundle(
                        task_store=self._task_store,
                        prepared=prepared,
                        cursor=cursor,
                    )
            return read_provider_projection_bundle(
                task_store=self._task_store,
                prepared=prepared,
                cursor=cursor,
            )

        return self._cached_live_value(
            execution_id,
            namespace="composition.provider-projection-bundle.v1",
            key=key,
            builder=build,
        )

    def _b05_context_index(self, state) -> _LiveB05ContextIndex:
        if not state.decoded_events:
            return _LiveB05ContextIndex(0, None, (), (), (), ())

        def build(previous: object | None) -> _LiveB05ContextIndex:
            prior = previous if type(previous) is _LiveB05ContextIndex else None
            latest_plan = None if prior is None else prior.latest_plan
            intents = [] if prior is None else list(prior.intents)
            projections = [] if prior is None else list(prior.projections)
            open_prepared = {} if prior is None else {
                item.step.step_id: item for item in prior.open_prepared
            }
            resolutions = [] if prior is None else list(prior.resolutions)
            observed = 0 if prior is None else prior.observed_sequence
            for item in _decoded_b05_suffix(state, after_sequence=observed):
                body = item.body
                if isinstance(body, PlanCommittedEventData):
                    latest_plan = body.plan
                    intents.clear()
                    projections.clear()
                elif isinstance(body, StepProjectionIntentEventData):
                    intents.append(item)
                elif isinstance(body, StepProjectionPreparedEventData):
                    projections.append(item)
                elif isinstance(body, StepPreparedEventData):
                    prepared = body.prepared
                    open_prepared[prepared.step.step_id] = prepared
                elif isinstance(body, StepClosedEventData):
                    closed = open_prepared.pop(body.step.step_id, None)
                    # Stable plans outlive individual turns. Retire only this
                    # Step's current authority, never an unfinished intent.
                    intents = [
                        candidate for candidate in intents
                        if candidate.body.step_id != body.step.step_id
                    ]
                    projections = [
                        candidate for candidate in projections
                        if not (
                            candidate.body.prepared.projection_request.step_id
                            == body.step.step_id
                            or (
                                closed is not None
                                and candidate.body.prepared.projection_request
                                == closed.projection_request
                            )
                        )
                    ]
                elif isinstance(body, ConsultationResolutionEventData):
                    resolutions.append((
                        body.resumed_generation,
                        item.record.transaction_sequence,
                        body,
                    ))
            return _LiveB05ContextIndex(
                observed_sequence=state.decoded_events[-1].record.transaction_sequence,
                latest_plan=latest_plan,
                intents=tuple(intents),
                projections=tuple(projections),
                open_prepared=tuple(
                    open_prepared[key] for key in sorted(open_prepared)
                ),
                resolutions=tuple(resolutions),
            )

        head_sequence = state.decoded_events[-1].record.transaction_sequence
        projected = self._project_current_value(
            state.execution_id,
            "composition.b05-context-index.v1",
            (state.generation,),
            head_sequence=head_sequence,
            head_transaction_sha256=(state.head_event_sha256 or "b05-empty"),
            builder=build,
        )
        if type(projected) is not _LiveB05ContextIndex:
            raise ContextAuthorityError("live B05 context index has a foreign type")
        return projected

    def _provider_exchanges(self, state) -> tuple[AtomicContextExchange, ...]:
        if not state.decoded_events:
            return ()

        def build(previous: object | None) -> _LiveProviderExchanges:
            prior = previous if type(previous) is _LiveProviderExchanges else None
            prepared = {} if prior is None else dict(prior.prepared)
            exchanges = {} if prior is None else dict(prior.exchanges)
            observed = 0 if prior is None else prior.observed_sequence
            for event in _decoded_b05_suffix(state, after_sequence=observed):
                sequence = event.record.transaction_sequence
                if isinstance(event.body, StepPreparedEventData):
                    source = event.body.prepared
                    prepared[source.step.step_id] = source
                    continue
                if not isinstance(event.body, StepCursorEventData):
                    continue
                cursor = event.body.cursor
                source = prepared.get(cursor.step_id)
                if source is None or cursor.kind is not CursorKind.PROVIDER_COMPLETED:
                    continue
                bundle = self._read_provider_projection_bundle(
                    prepared=source,
                    cursor=cursor,
                )
                if bundle is None:
                    continue
                product = bundle.model.payload.get("work_product")
                if (
                    not isinstance(product, Mapping)
                    or not isinstance(product.get("assistant_turn"), Mapping)
                ):
                    continue
                descriptor = bundle.descriptor
                registration = self._projector_registry.resolve(descriptor)
                if (
                    descriptor.created_sequence > sequence
                    or registration.policy.policy_sha256
                    != bundle.model.policy_sha256
                    or descriptor.call_ref != source.step.step_id
                    or descriptor.attempt_ref != cursor.attempt_id
                ):
                    raise ContextAuthorityError(
                        "provider work product is outside its context cut"
                    )
                exchange = AtomicContextExchange(
                    exchange_id="provider-exchange-" + canonical_sha256([
                        cursor.step_id, cursor.attempt_id, bundle.bundle_sha256,
                    ])[:48],
                    exchange_kind=AtomicExchangeKind.PROVIDER,
                    call_ref=descriptor.call_ref,
                    call_sha256=source.provider_request_sha256,
                    result_ref=descriptor.result_ref,
                    result_sha256=bundle.bundle_sha256,
                    terminal_state=AtomicExchangeTerminalState.SUCCEEDED,
                    raw_content_sha256=descriptor.artifact.sha256,
                    projection_bundle=bundle,
                    artifact_refs=bundle.lineage_artifact_refs,
                    provenance_refs=(descriptor.provenance,),
                    receipt_ref=descriptor.receipt_ref,
                    closed_sequence=sequence,
                )
                exchanges[exchange.exchange_id] = exchange
            return _LiveProviderExchanges(
                observed_sequence=state.decoded_events[-1].record.transaction_sequence,
                prepared=tuple(
                    (key, prepared[key]) for key in sorted(prepared)
                ),
                exchanges=tuple(
                    (key, exchanges[key]) for key in sorted(
                        exchanges,
                        key=lambda item: (
                            exchanges[item].closed_sequence,
                            item,
                        ),
                    )
                ),
            )

        head_sequence = state.decoded_events[-1].record.transaction_sequence
        projected = self._project_current_value(
            state.execution_id,
            "composition.provider-exchanges.v2",
            (state.generation, self._projector_registry.registry_sha256),
            head_sequence=head_sequence,
            head_transaction_sha256=(state.head_event_sha256 or "b05-empty"),
            builder=build,
        )
        if type(projected) is not _LiveProviderExchanges:
            raise ContextAuthorityError("live Provider context has a foreign type")
        return tuple(item for _key, item in projected.exchanges)

    @staticmethod
    def _protected_provider_exchange_ids(state, exchanges) -> tuple[str, ...]:
        del state, exchanges
        return ()

    def _atomic_exchanges(
        self,
        domain: DomainEventView,
        *,
        through_sequence: int,
        execution_id: str,
        generation: int,
        management_registry_sha256: str,
    ) -> tuple[AtomicContextExchange, ...]:
        management_snapshot = self._tool_registry.management_snapshot
        if management_snapshot.registry_sha256 != management_registry_sha256:
            raise ContextAuthorityError("B09 tool registry authority drifted")
        registered = {
            item.descriptor_ref: item for item in management_snapshot.descriptors
        }

        def exchange_from_record(event, record) -> AtomicContextExchange:
            pair = record.call_result_pair
            projected = record.projected_result
            if (
                record.phase
                not in {
                    GatewayAttemptPhase.TERMINAL,
                    GatewayAttemptPhase.OUTCOME_UNKNOWN,
                }
                or pair is None
                or projected is None
                or projected.artifact_bundle.descriptor.owner.task_execution_id
                != execution_id
            ):
                raise ContextAuthorityError(
                    "B09 Attempt lacks one closed atomic call/result pair"
                )
            bundle = projected.artifact_bundle
            descriptor = bundle.descriptor
            terminal_state = {
                "succeeded": AtomicExchangeTerminalState.SUCCEEDED,
                "failed": AtomicExchangeTerminalState.FAILED,
                "cancelled": AtomicExchangeTerminalState.CANCELLED,
                "outcome_unknown": AtomicExchangeTerminalState.OUTCOME_UNKNOWN,
            }.get(descriptor.terminal_state.value)
            if terminal_state is None:
                raise ContextAuthorityError("B09 terminal state is not context-safe")
            kind = (
                AtomicExchangeKind.WEB
                if descriptor.source_kind
                is ArtifactSourceKind.WEB_RESULT
                else AtomicExchangeKind.TOOL
            )
            return AtomicContextExchange(
                exchange_id=pair.pair_ref,
                exchange_kind=kind,
                call_ref=pair.call_ref,
                call_sha256=pair.request_sha256,
                result_ref=descriptor.result_ref,
                result_sha256=projected.projected_result_sha256,
                terminal_state=terminal_state,
                raw_content_sha256=descriptor.artifact.sha256,
                projection_bundle=bundle,
                tool_feedback=tool_result_feedback(projected.result),
                canonical_artifact_commits=projected.canonical_artifact_commits,
                artifact_refs=projected.context_artifact_refs(),
                provenance_refs=projected.context_provenance_refs(),
                receipt_ref=descriptor.receipt_ref,
                closed_sequence=event.transaction_sequence,
            )

        def build(previous: object | None) -> _LiveAtomicExchanges:
            prior = previous if type(previous) is _LiveAtomicExchanges else None
            latest = {} if prior is None else {
                key: (event, fact, record)
                for key, event, fact, record in prior.latest
            }
            exchanges = {} if prior is None else dict(prior.exchanges)
            touched: set[str] = set()
            observed = 0 if prior is None else prior.observed_sequence
            authority_cache = {}
            for event in _domain_event_suffix(
                domain,
                after_sequence=observed,
                through_sequence=through_sequence,
            ):
                if event.event_type != TOOL_ATTEMPT_SNAPSHOT_EVENT:
                    continue
                fact = _parse_b09_tool_attempt_fact(event.payload, source=event)
                record = _hydrate_b09_tool_attempt_fact(
                    fact,
                    store=self._task_store,
                    execution_id=execution_id,
                    authority_cache=authority_cache,
                    source=event,
                )
                frozen_descriptor = record.frozen_envelope.descriptor(
                    record.invocation.descriptor_ref
                )
                registered_descriptor = registered.get(
                    record.invocation.descriptor_ref
                )
                prior_attempt = latest.get(fact.attempt_ref)
                if (
                    fact.execution_id != execution_id
                    or record.invocation.execution_id != execution_id
                    or record.invocation.generation > generation
                    or event.generation > generation
                    or record.frozen_envelope.management_registry_sha256
                    != management_registry_sha256
                    or frozen_descriptor is None
                    or registered_descriptor is None
                    or frozen_descriptor != registered_descriptor
                    or (
                        prior_attempt is None
                        and (
                            fact.expected_record_sha256 is not None
                            or record.record_revision != 1
                        )
                    )
                    or (
                        prior_attempt is not None
                        and (
                            fact.expected_record_sha256
                            != prior_attempt[2].record_sha256
                            or record.record_revision
                            != prior_attempt[2].record_revision + 1
                        )
                    )
                ):
                    raise ContextAuthorityError(
                        "B09 Attempt snapshot chain or registry authority is invalid"
                    )
                latest[fact.attempt_ref] = (event, fact, record)
                touched.add(fact.attempt_ref)
            for attempt_ref in touched:
                event, _fact, record = latest[attempt_ref]
                exchanges[attempt_ref] = exchange_from_record(event, record)
            return _LiveAtomicExchanges(
                observed_sequence=through_sequence,
                latest=tuple(
                    (key, *latest[key]) for key in sorted(latest)
                ),
                exchanges=tuple(
                    (key, exchanges[key]) for key in sorted(exchanges)
                ),
            )

        head_sha256 = _domain_projection_head(
            domain,
            through_sequence=through_sequence,
        )
        projected = self._project_current_value(
            execution_id,
            "composition.atomic-exchanges.v2",
            (generation, management_registry_sha256),
            head_sequence=through_sequence,
            head_transaction_sha256=head_sha256,
            builder=build,
        )
        if type(projected) is not _LiveAtomicExchanges:
            raise ContextAuthorityError("live B09 context has a foreign type")
        return tuple(item for _key, item in projected.exchanges)

    def _child_assignments(
        self,
        domain: DomainEventView,
        *,
        through_sequence: int,
        execution_id: str,
        parent_main_agent,
    ) -> tuple[ChildAssignmentContext, ...]:
        def context_from_assignment(
            sequence: int,
            assignment: ChildAssignment,
        ) -> ChildAssignmentContext:
            return ChildAssignmentContext(
                assignment_id=assignment.assignment_id,
                child_name=assignment.child_name_lease.name_snapshot.display_name(),
                delegated_objective=assignment.delegated_objective[:1_024],
                delegated_objective_sha256=canonical_sha256(
                    assignment.delegated_objective[:1_024]
                ),
                work_disposition=assignment.work_disposition,
                delivery_state=assignment.delivery_state,
                resource_state=assignment.resource_state,
                parent_review=assignment.parent_review,
                result_available=assignment.child_result_record_id is not None,
                child_result_record_id=assignment.child_result_record_id,
                observed_sequence=sequence,
                assignment_sha256=canonical_sha256(assignment),
            )

        def build(previous: object | None) -> _LiveChildAssignments:
            prior = previous if type(previous) is _LiveChildAssignments else None
            latest = {} if prior is None else {
                key: (sequence, assignment)
                for key, sequence, assignment in prior.latest
            }
            contexts = {} if prior is None else {
                item.assignment_id: item for item in prior.contexts
            }
            observed = 0 if prior is None else prior.observed_sequence
            for event in _domain_event_suffix(
                domain,
                after_sequence=observed,
                through_sequence=through_sequence,
            ):
                if event.event_type != CHILD_ASSIGNMENT_SNAPSHOT_EVENT:
                    continue
                assignment = ChildAssignment.model_validate_json(
                    canonical_json_bytes(event.payload)
                )
                if (
                    assignment.task_execution_id != execution_id
                    or assignment.parent_main_agent.as_ref() != parent_main_agent
                ):
                    raise ContextAuthorityError(
                        "B08 Child assignment is outside the canonical parent ledger cut"
                    )
                prior_assignment = latest.get(assignment.assignment_id)
                if (
                    prior_assignment is not None
                    and prior_assignment[0] == event.transaction_sequence
                ):
                    if prior_assignment[1] != assignment:
                        raise ContextAuthorityError(
                            "B08 Child assignment has conflicting snapshots at one cut"
                        )
                    continue
                latest[assignment.assignment_id] = (
                    event.transaction_sequence,
                    assignment,
                )
                contexts[assignment.assignment_id] = context_from_assignment(
                    event.transaction_sequence,
                    assignment,
                )
            return _LiveChildAssignments(
                observed_sequence=through_sequence,
                latest=tuple(
                    (key, *latest[key]) for key in sorted(latest)
                ),
                contexts=tuple(contexts[key] for key in sorted(contexts)),
            )

        head_sha256 = _domain_projection_head(
            domain,
            through_sequence=through_sequence,
        )
        projected = self._project_current_value(
            execution_id,
            "composition.child-assignments.v2",
            (domain.generation, parent_main_agent),
            head_sequence=through_sequence,
            head_transaction_sha256=head_sha256,
            builder=build,
        )
        if type(projected) is not _LiveChildAssignments:
            raise ContextAuthorityError("live Child assignment context has a foreign type")
        return projected.contexts

    @probed("composition.child-results")
    def _pending_child_results(
        self,
        domain: DomainEventView,
        *,
        through_sequence: int,
        execution_id: str,
        parent_main_agent,
        include_consumed: bool = False,
    ) -> tuple[PendingChildResultContext, ...]:
        def context_from_result(event, result) -> PendingChildResultContext:
            terminal_state = (
                AtomicExchangeTerminalState.REPORT_MISSING
                if result.report_missing
                else AtomicExchangeTerminalState.OUTCOME_UNKNOWN
                if result.outcome_unknown
                else {
                    ChildWorkDisposition.COMPLETED: (
                        AtomicExchangeTerminalState.SUCCEEDED
                    ),
                    ChildWorkDisposition.FAILED: AtomicExchangeTerminalState.FAILED,
                    ChildWorkDisposition.CANCELLED: (
                        AtomicExchangeTerminalState.CANCELLED
                    ),
                }.get(result.terminal_disposition)
            )
            if terminal_state is None:
                raise ContextAuthorityError(
                    "B08 Child result terminal state is not context-safe"
                )
            receipt_refs: list[str] = []
            for receipt_ref in (
                *result.responsibility_receipt_refs,
                *(item.receipt_ref for item in result.effects),
            ):
                if receipt_ref is not None and receipt_ref not in receipt_refs:
                    receipt_refs.append(receipt_ref)
            summary = ChildContextSummary(
                assignment_id=result.assignment_id,
                terminal_state=terminal_state,
                conclusion=result.conclusion_summary,
                plan_recommendations=result.parent_plan_recommendations,
                unresolved_items=result.unresolved_items,
                artifact_refs=result.artifacts,
                provenance_refs=result.evidence,
                budget_consumed_sha256=canonical_sha256(result.budget_consumed),
                effect_receipt_refs=tuple(receipt_refs),
            )
            return PendingChildResultContext(
                assignment_id=result.assignment_id,
                child_result_record_id=result.child_result_record_id,
                child_result_sha256=canonical_sha256(result),
                committed_sequence=event.transaction_sequence,
                summary=summary,
            )

        def build(previous: object | None) -> _LiveChildResults:
            prior = previous if type(previous) is _LiveChildResults else None
            results = {} if prior is None else {
                key: (event, result, context)
                for key, event, result, context in prior.results
            }
            consumed = set() if prior is None else set(prior.consumed)
            observed = 0 if prior is None else prior.observed_sequence
            for event in _domain_event_suffix(
                domain,
                after_sequence=observed,
                through_sequence=through_sequence,
            ):
                if event.event_type == CHILD_RESULT_SNAPSHOT_EVENT:
                    encoded_result = canonical_json_bytes(event.payload)
                    record_probe_metric(
                        "composition.child-result-event-bytes",
                        units=len(encoded_result),
                    )
                    with probe_operation("composition.child-result-parse"):
                        result = ChildResultRecord.model_validate_json(encoded_result)
                    prior_result = results.get(result.assignment_id)
                    if (
                        result.task_execution_id != execution_id
                        or result.parent_main_agent != parent_main_agent
                        or result.committed_sequence != event.transaction_sequence
                        or (
                            prior_result is not None
                            and prior_result[1] != result
                        )
                    ):
                        raise ContextAuthorityError(
                            "B08 Child result is outside the canonical parent ledger cut"
                        )
                    results[result.assignment_id] = (
                        event,
                        result,
                        context_from_result(event, result),
                    )
                    record_probe_metric("composition.child-result-selected")
                elif event.event_type == INBOX_CONSUMED_EVENT:
                    inbox_id = event.payload.get("inbox_id")
                    if isinstance(inbox_id, str):
                        consumed.add(inbox_id)
            ordered = tuple(
                results[key][2] for key in sorted(
                    results,
                    key=lambda item: (
                        results[item][0].transaction_sequence,
                        item,
                    ),
                )
            )
            pending = tuple(
                item for item in ordered if item.assignment_id not in consumed
            )
            skipped = len(ordered) - len(pending)
            if skipped:
                record_probe_metric(
                    "composition.child-result-consumed-skip",
                    units=skipped,
                )
            return _LiveChildResults(
                observed_sequence=through_sequence,
                results=tuple(
                    (key, *results[key]) for key in sorted(results)
                ),
                consumed=frozenset(consumed),
                pending=pending,
                all_results=ordered,
            )

        head_sha256 = _domain_projection_head(
            domain,
            through_sequence=through_sequence,
        )
        projected = self._project_current_value(
            execution_id,
            "composition.child-results.v2",
            (domain.generation, parent_main_agent),
            head_sequence=through_sequence,
            head_transaction_sha256=head_sha256,
            builder=build,
        )
        if type(projected) is not _LiveChildResults:
            raise ContextAuthorityError("live Child result context has a foreign type")
        return projected.all_results if include_consumed else projected.pending

    def _build_snapshot_from_cut(
        self,
        cut: _AuthorityCut,
        execution_id: str,
    ) -> ContextAuthoritySnapshot:
        view = cut.view
        admission: AdmissionSnapshot | None = cut.admission
        if admission is None or view.current_session is None:
            raise ContextAuthorityError("Admission or current Session is unavailable")
        current_b05 = self._b05_codec.fold_read_stream(
            self._lifecycle,
            cut.domain,
        )
        b05_index = self._b05_context_index(current_b05)
        if b05_index.latest_plan is None:
            raise ContextAuthorityError("B05 has no current Plan authority")
        plan = require_autonomous_loop_plan(b05_index.latest_plan)
        session = view.current_session
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or view.task_execution.current_plan_revision_id != plan.plan_revision_id
            or plan.generation_fence != view.generation
            or session is None
        ):
            raise ContextAuthorityError(
                "latest Plan/Session is outside the active lifecycle fence"
            )
        active_items = tuple(
            item for item in plan.items if item.state is PlanItemState.ACTIVE
        )
        if len(active_items) != 1:
            raise ContextAuthorityError("latest Plan does not have one active item")
        intents = tuple(
            item for item in b05_index.intents
            if item.body.execution_id == execution_id
            and item.body.generation == plan.generation_fence
            and item.body.plan_revision_id == plan.plan_revision_id
            and item.body.active_plan_item_id == active_items[0].item_id
        )
        if len(intents) != 1:
            raise ContextAuthorityError(
                "active Step lacks one durable projection intent"
            )
        intent_item = intents[0]
        intent = intent_item.body
        if (
            intent.execution_id != execution_id
            or intent.generation != view.generation
            or intent.session_id != session.session_id
            or intent.lease_id != session.lease_id
            or session.lease_deadline_unix_ms is None
            or intent.lease_deadline_unix_ms > session.lease_deadline_unix_ms
        ):
            raise ContextAuthorityError(
                "projection intent is outside the current generation/lease fence"
            )
        projections = tuple(
            item for item in b05_index.projections
            if isinstance(item.body, StepProjectionPreparedEventData)
            and item.body.prepared.projection_request.execution_id == execution_id
            and item.body.prepared.projection_request.generation == intent.generation
            and item.body.prepared.projection_request.plan_revision_id
            == intent.plan_revision_id
            and item.body.prepared.projection_request.active_plan_item_id
            == intent.active_plan_item_id
            and item.body.prepared.projection_request.step_id in {None, intent.step_id}
        )
        if len(projections) > 1:
            raise ContextAuthorityError("projection authority is not unique")
        frozen = None
        if projections:
            prepared = projections[0].body
            request = prepared.prepared.projection_request
            expected = context_projection_request_from_intent(
                intent,
                committed_b04_sequence=(
                    intent.source_b04_head_sequence
                    if projections[0].record.transaction_sequence == intent_item.record.transaction_sequence
                    else intent_item.record.transaction_sequence
                ),
                committed_b04_transaction_sha256=(
                    intent.source_b04_head_transaction_sha256
                    if projections[0].record.transaction_sequence == intent_item.record.transaction_sequence
                    else intent_item.record.transaction_sha256
                ),
            )
            if request != expected:
                raise ContextAuthorityError("projection differs from durable intent")
            frozen = prepared.prepared.projection
            fence_sequence = request.b04_head_sequence
            fence_sha256 = request.b04_head_transaction_sha256
            if b05_index.open_prepared:
                if not any(
                    item.projection == frozen
                    for item in b05_index.open_prepared
                ):
                    raise ContextAuthorityError("open Step uses another projection")
        else:
            if (
                not _verify_lease_renewal_suffix(
                    self._lifecycle,
                    execution_id=execution_id,
                    predecessor_sequence=intent_item.record.transaction_sequence,
                    predecessor_sha256=intent_item.record.transaction_sha256,
                    successor=view,
                )
            ):
                raise ContextAuthorityError(
                    "unmaterialized projection intent is no longer the canonical head"
                )
            fence_sequence = intent_item.record.transaction_sequence
            fence_sha256 = intent_item.record.transaction_sha256

        return self._build_snapshot_from_intent_cut(
            cut, execution_id, intent=intent, current_b05=current_b05,
            b05_index=b05_index, plan=plan, fence_sequence=fence_sequence,
            fence_sha256=fence_sha256, frozen=frozen,
        )

    def read_step_preparation_candidate(
        self, intent: StepProjectionIntentEventData,
    ) -> ContextAuthoritySnapshot:
        """Build from an accepted source cut, before any preparation is durable."""
        cut = self._cut(intent.execution_id)
        current_b05 = self._b05_codec.fold_read_stream(self._lifecycle, cut.domain)
        index = self._b05_context_index(current_b05)
        if index.latest_plan is None or index.open_prepared:
            raise ContextAuthorityError("Step preparation candidate lacks an idle plan")
        if (
            canonical_sha256(index.latest_plan) != intent.plan_sha256
            or cut.view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or not _verify_lease_renewal_suffix(
                self._lifecycle, execution_id=intent.execution_id,
                predecessor_sequence=intent.source_b04_head_sequence,
                predecessor_sha256=intent.source_b04_head_transaction_sha256,
                successor=cut.view,
            )
        ):
            raise ContextAuthorityError("Step preparation candidate source is stale")
        return self._build_snapshot_from_intent_cut(
            cut, intent.execution_id, intent=intent, current_b05=current_b05,
            b05_index=index, plan=require_autonomous_loop_plan(index.latest_plan),
            fence_sequence=intent.source_b04_head_sequence,
            fence_sha256=intent.source_b04_head_transaction_sha256, frozen=None,
        )

    def _build_snapshot_from_intent_cut(
        self, cut, execution_id, *, intent, current_b05, b05_index, plan,
        fence_sequence, fence_sha256, frozen,
    ) -> ContextAuthoritySnapshot:
        view, admission, session = cut.view, cut.admission, cut.view.current_session
        if admission is None or session is None:
            raise ContextAuthorityError("Step preparation lost its admission or session")
        historical_b05 = self._verified_b05_prefix(
            current_b05,
            through_sequence=fence_sequence,
        )
        frozen_domain = self._domain_prefix(
            cut.domain,
            through_sequence=fence_sequence,
            head_transaction_sha256=fence_sha256,
            generation=intent.generation,
        )
        budget_cursor = _read_budget_projection(
            self._lifecycle,
            self._b06_codec,
            self._budget_projector,
            frozen_domain,
            _include_cursor=True,
            _namespace="composition.frozen-budget-state.v1",
        )
        budget = budget_cursor.state
        if (
            budget.envelope is None
            or budget.envelope.policy.settings_revision
            != intent.policy.settings_revision
            or budget.envelope.policy.admission_task_settings_sha256
            != intent.policy.admission_task_settings_sha256
        ):
            raise ContextAuthorityError("B06 budget policy is absent or drifted")
        registry_fence = cut[4]
        expected_registry_fence = (
            intent.route_registry_sha256,
            intent.policy_registry_sha256,
            intent.management_tool_registry_sha256,
            intent.projector_registry_sha256,
        )
        if registry_fence != expected_registry_fence:
            raise ContextAuthorityError("management registry authority drifted")
        if (
            admission.execution_id != execution_id
            or admission.request_sha256 != intent.admission_request_sha256
            or admission.task_settings_snapshot.snapshot_sha256
            != intent.route.admission_task_settings_sha256
            or admission.task_settings_snapshot.snapshot_sha256
            != intent.policy.admission_task_settings_sha256
            or view.task_execution.admission_task_settings_sha256
            != admission.task_settings_snapshot.snapshot_sha256
            or canonical_sha256(admission.request.goal) != intent.goal_sha256
            or canonical_sha256(admission.request.acceptance_contract)
            != intent.acceptance_contract_sha256
        ):
            raise ContextAuthorityError("Admission differs from projection intent")
        stored_checkpoint = cut.checkpoint
        checkpoint_payload = None
        if stored_checkpoint is not None:
            checkpoint_payload = validate_semantic_checkpoint_record(
                stored_checkpoint,
                execution_id=execution_id,
            )
        if (
            stored_checkpoint is not None
            and stored_checkpoint.sequence > fence_sequence
        ):
            raise ContextAuthorityError(
                "latest checkpoint is outside the context fence"
            )
        checkpoint = stored_checkpoint
        if checkpoint_payload is not None and (
            stored_checkpoint.generation != intent.generation
            or checkpoint_payload.state.context_revision
            != intent.policy.context_revision
        ):
            checkpoint = None
            checkpoint_payload = None
        if (
            (checkpoint is None) != (intent.compaction_revision == 0)
            or (
                checkpoint_payload is not None
                and checkpoint_payload.state.checkpoint_revision
                != intent.compaction_revision
            )
        ):
            raise ContextAuthorityError("checkpoint revision baseline is incomplete")
        exchanges = self._atomic_exchanges(
            cut.domain,
            through_sequence=fence_sequence,
            execution_id=execution_id,
            generation=intent.generation,
            management_registry_sha256=(intent.management_tool_registry_sha256),
        )
        exchanges = (*exchanges, *self._provider_exchanges(historical_b05))
        pending_child_results = self._pending_child_results(
            cut.domain,
            through_sequence=fence_sequence,
            execution_id=execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
        )
        current_child_results = self._pending_child_results(
            cut.domain,
            through_sequence=fence_sequence,
            execution_id=execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            include_consumed=True,
        )
        child_assignments = self._child_assignments(
            cut.domain,
            through_sequence=fence_sequence,
            execution_id=execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
        )
        artifact_refs: list[ArtifactRef] = []
        provenance_refs: list[ProvenanceRef] = []
        for exchange in exchanges:
            artifact_refs.extend(exchange.artifact_refs)
            provenance_refs.extend(exchange.provenance_refs)
        for child_result in current_child_results:
            artifact_refs.extend(child_result.summary.artifact_refs)
            provenance_refs.extend(child_result.summary.provenance_refs)
        unique_artifacts: dict[tuple[str, str], ArtifactRef] = {}
        for artifact in artifact_refs:
            key = (artifact.artifact_ref, artifact.sha256)
            if unique_artifacts.setdefault(key, artifact) != artifact:
                raise ContextAuthorityError("context artifact metadata conflicts")
        unique_provenance = {item.provenance_ref: item for item in provenance_refs}
        resolutions = tuple(
            item for resumed, sequence, item in b05_index.resolutions
            if resumed == intent.generation and sequence <= fence_sequence
        )
        assert session.lease_id is not None
        assert session.lease_deadline_unix_ms is not None
        policy = intent.policy
        policy_json = policy.model_dump(mode="json")
        return ContextAuthoritySnapshot(
            source_authority_ref=CONTEXT_AUTHORITY_REF,
            execution_id=execution_id,
            generation=intent.generation,
            b04_head_sequence=fence_sequence,
            b04_head_transaction_sha256=fence_sha256,
            session_id=intent.session_id,
            lease_id=intent.lease_id,
            lease_deadline_unix_ms=intent.lease_deadline_unix_ms,
            admission_request_sha256=intent.admission_request_sha256,
            latest_plan=plan,
            active_plan_item_id=intent.active_plan_item_id,
            authenticated_beichen_consultation_allowed=(
                view.task_execution.origin.origin_kind is TaskOriginKind.BEICHEN
                and view.task_execution.origin.beichen_consultation_allowed
            ),
            route=intent.route,
            settings_revision=policy.settings_revision,
            tool_policy_ref=policy.tool_policy_ref,
            tool_policy_sha256=policy.tool_policy_sha256,
            projector_registry_sha256=intent.projector_registry_sha256,
            system_policy=TrustedPromptFragment(
                fragment_ref=policy.system_policy_ref,
                content=policy_json["system_policy_content"],
                content_sha256=policy.system_policy_sha256,
            ),
            task_policy=TrustedPromptFragment(
                fragment_ref=policy.task_policy_ref,
                content=policy_json["task_policy_content"],
                content_sha256=policy.task_policy_sha256,
            ),
            output_schema_ref=policy.output_schema_ref,
            output_schema_sha256=policy.output_schema_sha256,
            projection_schema_ref=policy.projection_schema_ref,
            projection_schema_sha256=policy.projection_schema_sha256,
            registered_projection_ref=policy.registered_projection_ref,
            registered_projection_schema_sha256=(
                policy.registered_projection_schema_sha256
            ),
            context_projection_ref=policy.context_projection_ref,
            context_projection_schema_sha256=(policy.context_projection_schema_sha256),
            context_revision=policy.context_revision,
            compaction_revision=intent.compaction_revision,
            semantic_checkpoint=checkpoint,
            atomic_exchanges=exchanges,
            protected_provider_exchange_ids=self._protected_provider_exchange_ids(
                historical_b05, exchanges,
            ),
            pending_child_results=pending_child_results,
            child_assignments=child_assignments,
            artifact_refs=tuple(
                unique_artifacts[key] for key in sorted(unique_artifacts)
            ),
            provenance_refs=tuple(
                unique_provenance[key] for key in sorted(unique_provenance)
            ),
            budget_projection=self._budget_projection(budget),
            scoped_consultation_resolution=(resolutions[-1] if resolutions else None),
            frozen_open_step_projection=frozen,
            tool_authority=self._accept_runtime_tool_authority(
                intent.tool_authority
            ),
            child_allocation_guidance=intent.child_allocation_guidance,
        )

    def _snapshot_from_cut(
        self,
        cut: _AuthorityCut,
        execution_id: str,
    ) -> ContextAuthoritySnapshot:
        """Keep one current frozen-Step authority across irrelevant head advances."""

        view = cut.view
        admission = cut.admission
        session = view.current_session
        if admission is None or session is None:
            raise ContextAuthorityError("Admission or current Session is unavailable")
        lineage = (
            view.generation,
            admission.request_sha256,
            admission.task_settings_snapshot.snapshot_sha256,
            self._checkpoint_lineage(cut.checkpoint),
            *cut[4],
        )

        def build(previous: object | None) -> _LiveContextAuthority:
            if type(previous) is _LiveContextAuthority:
                snapshot = previous.snapshot
                frozen = snapshot.frozen_open_step_projection
                relevant_suffix = False
                for item in reversed(cut.domain.events):
                    if item.transaction_sequence <= previous.observed_head_sequence:
                        break
                    if frozen is None or item.event_type.startswith("b05."):
                        relevant_suffix = True
                        break
                if (
                    not relevant_suffix
                    and view.task_execution.lifecycle_state
                    is TaskLifecycleState.ACTIVE
                    and snapshot.generation == view.generation
                    and snapshot.latest_plan.plan_revision_id
                    == view.task_execution.current_plan_revision_id
                    and snapshot.session_id == session.session_id
                    and snapshot.lease_id == session.lease_id
                    and session.lease_deadline_unix_ms is not None
                    and session.lease_deadline_unix_ms
                    >= snapshot.lease_deadline_unix_ms
                ):
                    return _LiveContextAuthority(
                        observed_head_sequence=view.head_sequence,
                        observed_head_transaction_sha256=(
                            view.head_transaction_sha256
                        ),
                        snapshot=snapshot,
                    )
            return _LiveContextAuthority(
                observed_head_sequence=view.head_sequence,
                observed_head_transaction_sha256=view.head_transaction_sha256,
                snapshot=self._build_snapshot_from_cut(cut, execution_id),
            )

        projected = self._project_current_value(
            execution_id,
            "composition.current-context-authority.v2",
            lineage,
            head_sequence=view.head_sequence,
            head_transaction_sha256=view.head_transaction_sha256,
            builder=build,
        )
        if type(projected) is not _LiveContextAuthority:
            raise ContextAuthorityError("live context authority has a foreign type")
        return projected.snapshot

    def read_context_authority(
        self,
        execution_id: str,
    ) -> ContextAuthoritySnapshot | None:
        if not _production_component_ready(
            self,
            role="context_authority",
            reader=self._lifecycle,
        ):
            return None
        try:
            before = self._cut(execution_id)
            snapshot = self._snapshot_from_cut(before, execution_id)
            if type(snapshot) is not ContextAuthoritySnapshot:
                raise ContextAuthorityError("live context snapshot has a foreign type")
            after = self._cut(execution_id)
            if not self._lease_only_cut_successor(
                before,
                after,
                expected_checkpoint=before.checkpoint,
            ) or not _production_component_ready(
                self,
                role="context_authority",
                reader=self._lifecycle,
            ):
                raise ContextAuthorityError(
                    "canonical context authority changed during reconstruction"
                )
            return snapshot
        except Exception:
            return None


class _ProductionBinding:
    __slots__ = (
        "_active",
        "_targets",
        "_reader",
        "_composition",
        "_nonce",
        "_root",
        "_lease_manager",
        "_b05_registry",
        "_b06_registry",
        "_route_objects",
        "_model_route_objects",
        "_policy_objects",
        "_tool_snapshot",
        "_projector_objects",
        "_budget_policy",
        "_authority_refs",
        "_descriptors",
        "_sealed",
    )

    def __init__(self, composition: "WorkbenchV2ProductionComposition") -> None:
        self._sealed = False
        self._active = False
        self._reader = composition.lifecycle
        self._targets = MappingProxyType({
            "context_authority": composition.context_authority,
            "context_service": composition.context_service,
            "b05_verifier": composition.b05_verifier,
            "step_binding_verifier": composition.step_binding_verifier,
            "b06_verifier": composition.b06_verifier,
            "budget_governor": composition.budget_governor,
        })
        self._composition = composition
        self._nonce = composition._nonce
        self._root = composition.task_store.data_root
        self._lease_manager = composition.lease_manager
        self._b05_registry = tuple(sorted(composition.b05_codec._registry.items()))
        self._b06_registry = tuple(sorted(composition.b06_codec._registry.items()))
        self._route_objects = tuple(sorted(composition.route_registry._routes.items()))
        self._model_route_objects = tuple(
            sorted(composition.route_registry._model_routes.items())
        )
        self._policy_objects = tuple(
            sorted(composition.policy_registry._policies.items())
        )
        self._tool_snapshot = composition.tool_registry.management_snapshot
        self._projector_objects = tuple(
            sorted(composition.projector_registry._registrations.items())
        )
        self._budget_policy = composition.budget_policy_resolver._policy
        self._authority_refs = (
            composition.b05_verifier._authority_ref,
            composition.step_binding_verifier._authority_ref,
            composition.b06_verifier._authority_ref,
            composition.budget_governor._authority_ref,
        )
        self._descriptors = (
            (
                TaskExecutionStore,
                "load_checkpoint",
                TaskExecutionStore.load_checkpoint,
            ),
            (TaskExecutionStore, "put_artifact", TaskExecutionStore.put_artifact),
            (
                LifecycleController,
                "read_lifecycle_view",
                LifecycleController.read_lifecycle_view,
            ),
            (
                LifecycleController,
                "read_domain_events",
                LifecycleController.read_domain_events,
            ),
            (
                MainSessionLeaseManager,
                "apply_fenced_domain_mutation",
                MainSessionLeaseManager.apply_fenced_domain_mutation,
            ),
            (
                AdmissionController,
                "read_admission_snapshot",
                AdmissionController.read_admission_snapshot,
            ),
            (
                ManagementRouteRegistry,
                "freeze_route",
                ManagementRouteRegistry.freeze_route,
            ),
            (
                ManagementContextPolicyRegistry,
                "resolve",
                ManagementContextPolicyRegistry.resolve,
            ),
            (
                UnifiedToolRegistry,
                "freeze_task_envelope",
                UnifiedToolRegistry.freeze_task_envelope,
            ),
            (
                OutputProjectorRegistry,
                "resolve",
                OutputProjectorRegistry.resolve,
            ),
            (
                CanonicalContextAuthority,
                "read_context_authority",
                CanonicalContextAuthority.read_context_authority,
            ),
            (
                CanonicalContextAuthority,
                "prepare_step_projection_intent",
                CanonicalContextAuthority.prepare_step_projection_intent,
            ),
            (
                CanonicalContextAuthority,
                "verify_step_projection_intent",
                CanonicalContextAuthority.verify_step_projection_intent,
            ),
            (
                ContextArtifactService,
                "build_final_projection",
                ContextArtifactService.build_final_projection,
            ),
            (
                ContextArtifactService,
                "build_step_projection_prepared",
                ContextArtifactService.build_step_projection_prepared,
            ),
            (
                ContextArtifactService,
                "verify_step_projection_prepared",
                ContextArtifactService.verify_step_projection_prepared,
            ),
            (B05DomainVerifier, "__call__", B05DomainVerifier.__call__),
            (
                DurableStepGrantBindingVerifier,
                "verify_step_budget_request",
                DurableStepGrantBindingVerifier.verify_step_budget_request,
            ),
            (
                B05ContinuationReviewBindingVerifier,
                "verify_continuation_review_request",
                B05ContinuationReviewBindingVerifier.verify_continuation_review_request,
            ),
            (B06DomainVerifier, "__call__", B06DomainVerifier.__call__),
        ) + tuple(
            (owner, name, raw_descriptor)
            for owner in (
                ManagementRouteRegistry,
                ManagementContextPolicyRegistry,
                UnifiedToolRegistry,
                OutputProjectorRegistry,
                B05EventCodec,
                B06EventCodec,
                BudgetLedgerProjector,
                StaticBudgetPolicyResolver,
                CanonicalContextAuthority,
                ContextArtifactService,
                B05DomainVerifier,
                DurableStepGrantBindingVerifier,
                B05ContinuationReviewBindingVerifier,
                B06DomainVerifier,
                BudgetGovernor,
            )
            for name, raw_descriptor in owner.__dict__.items()
            if callable(getattr(owner, name, None))
            or isinstance(raw_descriptor, property)
        )
        self._sealed = True

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProductionCompositionError("production binding is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("production binding cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("production binding cannot be copied")

    def __reduce__(self):
        raise TypeError("production binding cannot be serialized")

    def ready(self, target: object, *, role: str, reader: object) -> bool:
        return bool(
            getattr(self, "_active", False)
            and reader is self._reader
            and target is not None
            and self._targets.get(role) is target
        )

    def validate_graph(self, target: object, *, role: str, reader: object) -> bool:
        """Validate at assembly/change boundaries, never on ordinary reads."""
        try:
            composition = self._composition
            tool_snapshot = composition.tool_registry.management_snapshot
            tool_unsigned = tool_snapshot.model_dump(
                mode="json",
                exclude={"registry_sha256"},
            )
            budget_policy = composition.budget_policy_resolver._policy
            budget_policy_sha256 = canonical_sha256(
                budget_policy.model_dump(
                    mode="json",
                    exclude={"policy_sha256"},
                )
            )
            expected = {
                "context_authority": composition.context_authority,
                "context_service": composition.context_service,
                "b05_verifier": composition.b05_verifier,
                "step_binding_verifier": composition.step_binding_verifier,
                "b06_verifier": composition.b06_verifier,
                "budget_governor": composition.budget_governor,
            }.get(role)
            if (
                type(composition) is not WorkbenchV2ProductionComposition
                or not composition._sealed
                or not self._sealed
                or composition._nonce is not self._nonce
                or expected is not target
                or reader is not composition.lifecycle
                or composition.task_store.data_root != self._root
                or composition.lifecycle.task_store is not composition.task_store
                or composition.admission.task_store is not composition.task_store
                or composition.lease_manager is not self._lease_manager
                or composition.lease_manager.task_store is not composition.task_store
                or composition.lease_manager.lifecycle is not composition.lifecycle
                or getattr(
                    composition.lifecycle,
                    "_workbench_v2_production_composition",
                    None,
                )
                is not self
                or composition.context_authority._task_store
                is not composition.task_store
                or composition.context_authority._lifecycle is not composition.lifecycle
                or composition.context_authority._admission is not composition.admission
                or composition.context_authority._b05_codec is not composition.b05_codec
                or composition.context_authority._b06_codec is not composition.b06_codec
                or composition.context_authority._budget_projector
                is not composition.budget_projector
                or composition.context_authority._route_registry
                is not composition.route_registry
                or composition.context_authority._policy_registry
                is not composition.policy_registry
                or composition.context_authority._tool_registry
                is not composition.tool_registry
                or composition.context_authority._projector_registry
                is not composition.projector_registry
                or composition.context_service._admission is not composition.admission
                or composition.context_service._authority
                is not composition.context_authority
                or composition.context_service._artifact_store
                is not composition.task_store
                or composition.context_service._fault_injector is not None
                or composition.b05_verifier._reader is not composition.lifecycle
                or composition.b05_verifier._codec is not composition.b05_codec
                or composition.b05_verifier._projection_service
                is not composition.context_service
                or composition.b05_verifier._unit_test_projection_facts
                or composition.step_binding_verifier._reader
                is not composition.lifecycle
                or composition.step_binding_verifier._codec is not composition.b05_codec
                or composition.step_binding_verifier._artifact_store
                is not composition.task_store
                or composition.step_binding_verifier._context_service
                is not composition.context_service
                or composition.step_binding_verifier._b05_verifier
                is not composition.b05_verifier
                or composition.b06_verifier._reader is not composition.lifecycle
                or composition.b06_verifier._codec is not composition.b06_codec
                or composition.b06_verifier._projector
                is not composition.budget_projector
                or composition.b06_verifier._policy_resolver
                is not composition.budget_policy_resolver
                or composition.b06_verifier._step_binding_verifier
                is not composition.step_binding_verifier
                or composition.continuation_binding_verifier._reader
                is not composition.lifecycle
                or composition.continuation_binding_verifier._codec
                is not composition.b05_codec
                or composition.b06_verifier._continuation_binding_verifier
                is not composition.continuation_binding_verifier
                or composition.budget_governor._reader is not composition.lifecycle
                or composition.budget_governor._writer is not composition.lease_manager
                or composition.budget_governor._codec is not composition.b06_codec
                or composition.budget_governor._projector
                is not composition.budget_projector
                or composition.budget_governor._policy_resolver
                is not composition.budget_policy_resolver
                or composition.budget_governor._production_verifier
                is not composition.b06_verifier
                or composition.budget_governor._authority_ref != B06_AUTHORITY_REF
                or composition.budget_governor._clock
                is not composition.lease_manager._wall_clock
                or (
                    composition.b05_verifier._authority_ref,
                    composition.step_binding_verifier._authority_ref,
                    composition.b06_verifier._authority_ref,
                    composition.budget_governor._authority_ref,
                )
                != self._authority_refs
                or self._authority_refs[0] != B05_AUTHORITY_REF
                or self._authority_refs[1] != "workbench:v2:durable-step-grant-binding"
                or self._authority_refs[2] != B06_AUTHORITY_REF
                or self._authority_refs[3] != B06_AUTHORITY_REF
                or composition.b06_verifier._allow_nonproduction_step_binding
                or not _kernel_tool_verifier_ports_ready(composition)
                or composition.lifecycle._domain_mutation_verifiers.get(
                    B05_AUTHORITY_REF
                )
                is not composition.b05_verifier
                or composition.lifecycle._domain_mutation_verifiers.get(
                    composition.b06_verifier._authority_ref
                )
                is not composition.b06_verifier
                or tuple(sorted(composition.b05_codec._registry.items()))
                != self._b05_registry
                or tuple(sorted(composition.b06_codec._registry.items()))
                != self._b06_registry
                or len(composition.route_registry._routes) != len(self._route_objects)
                or any(
                    composition.route_registry._routes.get(key) is not value
                    for key, value in self._route_objects
                )
                or len(composition.route_registry._model_routes)
                != len(self._model_route_objects)
                or any(
                    composition.route_registry._model_routes.get(key) is not value
                    for key, value in self._model_route_objects
                )
                or len(composition.policy_registry._policies)
                != len(self._policy_objects)
                or any(
                    composition.policy_registry._policies.get(key) is not value
                    for key, value in self._policy_objects
                )
                or tool_snapshot is not self._tool_snapshot
                or canonical_sha256(tool_unsigned) != tool_snapshot.registry_sha256
                or len(composition.tool_registry._descriptors)
                != len(tool_snapshot.descriptors)
                or any(
                    composition.tool_registry._descriptors.get(
                        descriptor.descriptor_ref
                    )
                    != descriptor
                    for descriptor in tool_snapshot.descriptors
                )
                or len(composition.projector_registry._registrations)
                != len(self._projector_objects)
                or any(
                    composition.projector_registry._registrations.get(key) is not value
                    for key, value in self._projector_objects
                )
                or budget_policy is not self._budget_policy
                or composition.route_registry.registry_sha256
                != composition._route_registry_sha256
                or composition.policy_registry.registry_sha256
                != composition._policy_registry_sha256
                or composition.tool_registry.management_snapshot.registry_sha256
                != composition._tool_registry_sha256
                or composition.projector_registry.registry_sha256
                != composition._projector_registry_sha256
                or not composition.projector_registry._sealed
                or composition.budget_policy_resolver._policy.policy_sha256
                != composition._budget_policy_sha256
                or not composition.budget_policy_resolver._sealed
                or budget_policy_sha256 != composition._budget_policy_sha256
                or composition.budget_policy_resolver._admission
                is not composition.admission
                or composition.budget_policy_resolver._lifecycle
                is not composition.lifecycle
            ):
                return False
            for owner, name, descriptor in self._descriptors:
                if owner.__dict__.get(name) is not descriptor:
                    return False
            for component in (
                composition.context_authority,
                composition.context_service,
                composition.b05_verifier,
                composition.step_binding_verifier,
                composition.b06_verifier,
                composition.budget_governor,
            ):
                if getattr(component, "_production_composition", None) is not self:
                    return False

            def protected_names(owner: type) -> tuple[str, ...]:
                return tuple(
                    name
                    for descriptor_owner, name, _descriptor in self._descriptors
                    if descriptor_owner is owner
                )

            instance_methods = (
                (
                    composition.task_store,
                    ("load_checkpoint", "put_artifact"),
                ),
                (
                    composition.lifecycle,
                    ("read_lifecycle_view", "read_domain_events"),
                ),
                (
                    composition.lease_manager,
                    ("apply_fenced_domain_mutation",),
                ),
                (composition.admission, ("read_admission_snapshot",)),
                (
                    composition.route_registry,
                    protected_names(ManagementRouteRegistry),
                ),
                (
                    composition.policy_registry,
                    protected_names(ManagementContextPolicyRegistry),
                ),
                (
                    composition.tool_registry,
                    protected_names(UnifiedToolRegistry),
                ),
                (
                    composition.projector_registry,
                    protected_names(OutputProjectorRegistry),
                ),
                (composition.b05_codec, protected_names(B05EventCodec)),
                (composition.b06_codec, protected_names(B06EventCodec)),
                (
                    composition.budget_projector,
                    protected_names(BudgetLedgerProjector),
                ),
                (
                    composition.budget_policy_resolver,
                    protected_names(StaticBudgetPolicyResolver),
                ),
                (
                    composition.context_authority,
                    protected_names(CanonicalContextAuthority),
                ),
                (
                    composition.context_service,
                    protected_names(ContextArtifactService),
                ),
                (
                    composition.b05_verifier,
                    protected_names(B05DomainVerifier),
                ),
                (
                    composition.step_binding_verifier,
                    protected_names(DurableStepGrantBindingVerifier),
                ),
                (
                    composition.b06_verifier,
                    protected_names(B06DomainVerifier),
                ),
                (
                    composition.budget_governor,
                    protected_names(BudgetGovernor),
                ),
            )
            if any(
                name in getattr(component, "__dict__", {})
                for component, names in instance_methods
                for name in names
            ):
                return False
            return True
        except Exception:
            return False


def _production_component_ready(
    target: object,
    *,
    role: str,
    reader: object,
) -> bool:
    binding = getattr(target, "_production_composition", None)
    return bool(
        type(binding) is _ProductionBinding
        and binding.ready(target, role=role, reader=reader)
    )


class WorkbenchV2ProductionComposition:
    """The sole exact B05/B06/B07 production composer on one canonical root."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        lifecycle: LifecycleController,
        admission: AdmissionController,
        lease_manager: MainSessionLeaseManager,
        route_registry: ManagementRouteRegistry,
        policy_registry: ManagementContextPolicyRegistry,
        tool_registry: UnifiedToolRegistry,
        projector_registry: OutputProjectorRegistry,
        budget_policy_resolver: StaticBudgetPolicyResolver,
    ) -> None:
        if (
            type(task_store) is not TaskExecutionStore
            or type(lifecycle) is not LifecycleController
            or type(admission) is not AdmissionController
            or type(lease_manager) is not MainSessionLeaseManager
            or type(route_registry) is not ManagementRouteRegistry
            or type(policy_registry) is not ManagementContextPolicyRegistry
            or type(tool_registry) is not UnifiedToolRegistry
            or type(projector_registry) is not OutputProjectorRegistry
            or type(budget_policy_resolver) is not StaticBudgetPolicyResolver
        ):
            raise ProductionCompositionError(
                "production composition requires exact Workbench-owned components"
            )
        if (
            lifecycle.task_store is not task_store
            or admission.task_store is not task_store
            or lease_manager.task_store is not task_store
            or lease_manager.lifecycle is not lifecycle
            or admission.data_root != task_store.data_root
            or lifecycle.data_root != task_store.data_root
            or not projector_registry._sealed
        ):
            raise ProductionCompositionError(
                "production components do not share one root"
            )
        tool_snapshot = tool_registry.management_snapshot
        try:
            from .tools.web import _verify_web_management_inputs

            _verify_web_management_inputs(
                tool_registry=tool_registry,
                projector_registry=projector_registry,
            )
        except Exception as exc:
            raise ProductionCompositionError(
                "production composition requires the pre-sealed B12 descriptor/projector pair"
            ) from exc
        if (
            budget_policy_resolver._admission is not admission
            or budget_policy_resolver._lifecycle is not lifecycle
        ):
            raise ProductionCompositionError(
                "production budget policy must derive from the shared admission authority"
            )
        existing_b05 = lifecycle._domain_mutation_verifiers.get(B05_AUTHORITY_REF)
        if (
            getattr(
                lifecycle,
                "_workbench_v2_production_composition",
                None,
            )
            is not None
        ):
            raise ProductionCompositionError("production composition is already owned")
        if existing_b05 is not None and (
            type(existing_b05) is not B05DomainVerifier
            or existing_b05.production_projection_composed
            or existing_b05._authority_ref != B05_AUTHORITY_REF
        ):
            raise ProductionCompositionError("B05 authority is already owned")
        if B06_AUTHORITY_REF in lifecycle._domain_mutation_verifiers:
            raise ProductionCompositionError("B06 authority is already owned")

        self._sealed = False
        self._nonce = object()
        self._kernel_binding: object | None = None
        self.task_store = task_store
        self.lifecycle = lifecycle
        self.admission = admission
        self.lease_manager = lease_manager
        self.route_registry = route_registry
        self.policy_registry = policy_registry
        self.tool_registry = tool_registry
        self.projector_registry = projector_registry
        self.budget_policy_resolver = budget_policy_resolver
        self.b05_codec = B05EventCodec(b05_event_registry(), artifact_store=task_store)
        self.b06_codec = B06EventCodec(b06_event_registry())
        self.budget_projector = BudgetLedgerProjector()
        self.context_authority = CanonicalContextAuthority(
            task_store=task_store,
            lifecycle=lifecycle,
            admission=admission,
            b05_codec=self.b05_codec,
            b06_codec=self.b06_codec,
            budget_projector=self.budget_projector,
            route_registry=route_registry,
            policy_registry=policy_registry,
            tool_registry=tool_registry,
            projector_registry=projector_registry,
        )
        self.context_service = ContextArtifactService(
            admission=admission,
            authority=self.context_authority,
            artifact_store=task_store,
        )
        self.b05_verifier = B05DomainVerifier(
            reader=lifecycle,
            codec=self.b05_codec,
            projection_service=self.context_service,
        )
        self.step_binding_verifier = DurableStepGrantBindingVerifier(
            reader=lifecycle,
            codec=self.b05_codec,
            artifact_store=task_store,
            context_service=self.context_service,
            b05_verifier=self.b05_verifier,
        )
        self.continuation_binding_verifier = B05ContinuationReviewBindingVerifier(
            reader=lifecycle,
            codec=self.b05_codec,
        )
        self.b06_verifier = B06DomainVerifier(
            reader=lifecycle,
            codec=self.b06_codec,
            projector=self.budget_projector,
            policy_resolver=budget_policy_resolver,
            step_binding_verifier=self.step_binding_verifier,
            continuation_binding_verifier=self.continuation_binding_verifier,
        )
        self.budget_governor = BudgetGovernor(
            reader=lifecycle,
            writer=lease_manager,
            codec=self.b06_codec,
            projector=self.budget_projector,
            policy_resolver=budget_policy_resolver,
            production_verifier=self.b06_verifier,
            clock=lease_manager._wall_clock,
        )
        self._route_registry_sha256 = route_registry.registry_sha256
        self._policy_registry_sha256 = policy_registry.registry_sha256
        self._tool_registry_sha256 = tool_snapshot.registry_sha256
        self._projector_registry_sha256 = projector_registry.registry_sha256
        self._budget_policy_sha256 = budget_policy_resolver._policy.policy_sha256
        binding = _ProductionBinding(self)
        self.context_authority._production_composition = binding
        self.context_service._production_composition = binding
        self.b05_verifier._production_composition = binding
        self.step_binding_verifier._production_composition = binding
        self.b06_verifier._production_composition = binding
        self.budget_governor._production_composition = binding
        lifecycle._domain_mutation_verifiers[B05_AUTHORITY_REF] = self.b05_verifier
        lifecycle._domain_mutation_verifiers[B06_AUTHORITY_REF] = self.b06_verifier
        lifecycle._workbench_v2_production_composition = binding
        self._sealed = True
        if not self._component_graph_ready():
            raise ProductionCompositionError("production composition self-check failed")
        object.__setattr__(binding, "_active", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProductionCompositionError("production composition is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("production composition cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("production composition cannot be copied")

    def __reduce__(self):
        raise TypeError("production composition cannot be serialized")

    @property
    def production_ready(self) -> bool:
        try:
            from .kernel import _kernel_owns_composition

            return bool(_kernel_owns_composition(self._kernel_binding, self))
        except Exception:
            return False

    def resolve_execution_materialization(
        self,
        execution_id: str,
    ) -> ExecutionSettingsMaterialization:
        """Project route/context/budget from one verified durable admission fact."""

        view = self.lifecycle.read_lifecycle_view(execution_id)
        admission = self.admission.read_admission_snapshot(execution_id)
        if admission is None:
            raise ProductionCompositionError(
                "execution has no durable admission settings authority"
            )
        task = view.task_execution
        _validated_task_settings(task, admission)
        settings = admission.task_settings_snapshot
        identity = task.main_agent_identity
        materialization_identity = (
            admission.request_sha256,
            settings.snapshot_sha256,
            task.task_port_ref,
            task.admission_task_settings_sha256,
            identity.agent_authority_namespace,
            identity.agent_id,
            self._route_registry_sha256,
            self._policy_registry_sha256,
            self._budget_policy_sha256,
        )

        def materialize() -> ExecutionSettingsMaterialization:
            route = self.route_registry.materialize_task_route(
                task_execution=task,
                admission_snapshot=admission,
            )
            context_policy = self.policy_registry.materialize_task_policy(
                task_execution=task,
                admission_snapshot=admission,
            )
            owner_sha256 = canonical_sha256(identity.as_ref())
            budget_policy = self.budget_policy_resolver.resolve_policy(
                execution_id=execution_id,
                main_agent_owner_sha256=owner_sha256,
            )
            if budget_policy is None:
                raise ProductionCompositionError(
                    "execution budget policy lacks durable admission authority"
                )
            return ExecutionSettingsMaterialization(
                execution_id=execution_id,
                admission=admission,
                route=route,
                context_policy=context_policy,
                budget_policy=budget_policy,
                admission_task_settings_sha256=settings.snapshot_sha256,
            )

        cached = getattr(self.task_store, "_cached_live_value", None)
        if not callable(cached):
            return materialize()
        cell = cached(
            execution_id,
            "composition.execution-settings-materialization.v1",
            "current",
            _ExecutionSettingsMaterializationCell,
            immutable=True,
        )
        if type(cell) is not _ExecutionSettingsMaterializationCell:
            raise ProductionCompositionError(
                "execution materialization cache contains a foreign value"
            )
        return cell.resolve(
            admission=admission,
            identity=materialization_identity,
            builder=materialize,
        )

    def resolve_task_route(self, execution_id: str) -> FrozenRouteSnapshot:
        return self.resolve_execution_materialization(execution_id).route

    def _component_graph_ready(self) -> bool:
        binding = getattr(self.b06_verifier, "_production_composition", None)
        return bool(
            type(binding) is _ProductionBinding
            and binding.validate_graph(
                self.b06_verifier,
                role="b06_verifier",
                reader=self.lifecycle,
            )
            and self.b06_verifier.composed
            and type(self.b06_verifier._step_binding_verifier)
            is DurableStepGrantBindingVerifier
            and self.b06_verifier._step_binding_verifier
            is self.step_binding_verifier
        )

    def _bind_unique_kernel(self, kernel: object) -> None:
        from .kernel import (
            _issue_composition_kernel_binding,
            _kernel_is_issued,
        )

        if (
            not _kernel_is_issued(kernel)
            or getattr(kernel, "composition", None) is not self
            or self._kernel_binding is not None
            or not self._component_graph_ready()
        ):
            raise ProductionCompositionError(
                "production composition kernel binding is foreign or duplicated"
            )
        object.__setattr__(
            self,
            "_kernel_binding",
            _issue_composition_kernel_binding(kernel, self),
        )

    def _bind_kernel_tool_verifier_ports(
        self,
        kernel: object,
        ports: B03TaskRoutedToolVerifierPorts,
    ) -> None:
        from .kernel import (
            _bind_composition_kernel_tool_ports,
            _composition_kernel_binding_is_exact,
            _kernel_is_issued,
        )

        verifier = self.b06_verifier
        if (
            not _composition_kernel_binding_is_exact(
                self._kernel_binding,
                self,
                kernel,
            )
            or not _kernel_is_issued(kernel)
            or getattr(kernel, "composition", None) is not self
            or getattr(kernel, "_tool_verifier_ports", None) is not ports
            or type(ports) is not B03TaskRoutedToolVerifierPorts
            or ports._store is not self.task_store
            or ports._lifecycle is not self.lifecycle
            or any(
                item is not None
                for item in (
                    verifier._dispatch_binding_verifier,
                    verifier._progress_binding_verifier,
                    verifier._usage_measurement_verifier,
                )
            )
        ):
            raise ProductionCompositionError(
                "kernel tool verifier ports are foreign or duplicated"
            )
        if not _bind_composition_kernel_tool_ports(
            self._kernel_binding,
            self,
            kernel,
            ports,
        ):
            raise ProductionCompositionError(
                "kernel tool verifier port claim is duplicated"
            )
        verifier._dispatch_binding_verifier = ports
        verifier._progress_binding_verifier = ports
        verifier._usage_measurement_verifier = ports
        if not self._component_graph_ready():
            verifier._dispatch_binding_verifier = None
            verifier._progress_binding_verifier = None
            verifier._usage_measurement_verifier = None
            object.__setattr__(verifier._production_composition, "_active", False)
            raise ProductionCompositionError(
                "kernel tool verifier ports did not close the production graph"
            )
        object.__setattr__(verifier._production_composition, "_active", True)

    def _rollback_unique_kernel(self, kernel: object) -> None:
        """Remove activation-only registrations before the root is poisoned."""

        from .kernel import (
            _composition_kernel_binding_is_exact,
            _kernel_is_issued,
        )

        if (
            not _kernel_is_issued(kernel)
            or not callable(getattr(kernel, "_activation_is_open", None))
            or not kernel._activation_is_open()
            or getattr(kernel, "composition", None) is not self
            or not _composition_kernel_binding_is_exact(
                self._kernel_binding,
                self,
                kernel,
            )
        ):
            raise ProductionCompositionError(
                "production composition rollback is foreign"
            )
        verifier = self.b06_verifier
        verifier._dispatch_binding_verifier = None
        verifier._progress_binding_verifier = None
        verifier._usage_measurement_verifier = None
        object.__setattr__(verifier._production_composition, "_active", False)
        object.__setattr__(self, "_kernel_binding", None)

    def _preflight_terminal_retirement(
        self,
        kernel: object,
        *,
        retirement_capability: object,
        expect_child_retired: bool = True,
    ) -> None:
        """Prove the exact published core graph before terminal detachment."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ProductionCompositionError(
                "production composition retirement lacks kernel authority"
            )
        validate(retirement_capability, component="composition")
        from .kernel import _composition_kernel_binding_is_exact

        binding = getattr(
            self.lifecycle,
            "_workbench_v2_production_composition",
            None,
        )
        component_bindings = tuple(
            getattr(component, "_production_composition", None)
            for component in (
                self.context_authority,
                self.context_service,
                self.b05_verifier,
                self.step_binding_verifier,
                self.b06_verifier,
                self.budget_governor,
            )
        )
        child_extension = getattr(self.b06_verifier, "_b08_extension", None)
        if (
            getattr(kernel, "composition", None) is not self
            or not self.production_ready
            or not _composition_kernel_binding_is_exact(
                self._kernel_binding,
                self,
                kernel,
            )
            or binding is None
            or any(item is not binding for item in component_bindings)
            or self.lifecycle._domain_mutation_verifiers.get(B05_AUTHORITY_REF)
            is not self.b05_verifier
            or self.lifecycle._domain_mutation_verifiers.get(B06_AUTHORITY_REF)
            is not self.b06_verifier
            or self.b06_verifier._dispatch_binding_verifier
            is not self._tool_verifier_ports(kernel)
            or self.b06_verifier._progress_binding_verifier
            is not self._tool_verifier_ports(kernel)
            or self.b06_verifier._usage_measurement_verifier
            is not self._tool_verifier_ports(kernel)
            or (
                expect_child_retired
                and child_extension is not None
            )
            or (
                not expect_child_retired
                and (
                    child_extension is None
                    or not child_extension.ready(reader=self.lifecycle)
                )
            )
        ):
            raise ProductionCompositionError(
                "production composition retirement graph is foreign or incomplete"
            )

    @staticmethod
    def _tool_verifier_ports(kernel: object) -> object:
        return getattr(kernel, "_tool_verifier_ports", None)

    def _retire_terminal_kernel(
        self,
        kernel: object,
        *,
        retirement_capability: object,
    ) -> None:
        """Detach the published B05/B06/B07 owner graph at durable zero."""

        self._preflight_terminal_retirement(
            kernel,
            retirement_capability=retirement_capability,
        )
        verifier = self.b06_verifier
        verifier._dispatch_binding_verifier = None
        verifier._progress_binding_verifier = None
        verifier._usage_measurement_verifier = None
        binding = self.lifecycle._workbench_v2_production_composition
        object.__setattr__(binding, "_active", False)
        for component in (
            self.context_authority,
            self.context_service,
            self.b05_verifier,
            self.step_binding_verifier,
            self.b06_verifier,
            self.budget_governor,
        ):
            component._production_composition = None
        self.lifecycle._domain_mutation_verifiers.pop(B05_AUTHORITY_REF)
        self.lifecycle._domain_mutation_verifiers.pop(B06_AUTHORITY_REF)
        self.lifecycle._workbench_v2_production_composition = None
        object.__setattr__(self, "_kernel_binding", None)
        if (
            binding is None
            or self.production_ready
            or any(
                getattr(component, "_production_composition", None) is not None
                for component in (
                    self.context_authority,
                    self.context_service,
                    self.b05_verifier,
                    self.step_binding_verifier,
                    self.b06_verifier,
                    self.budget_governor,
                )
            )
            or B05_AUTHORITY_REF in self.lifecycle._domain_mutation_verifiers
            or B06_AUTHORITY_REF in self.lifecycle._domain_mutation_verifiers
        ):
            raise ProductionCompositionError(
                "production composition terminal retirement was incomplete"
            )

    @property
    def system_release_ready(self) -> bool:
        """G1/G2/G3 and the remaining subsystems are intentionally not claimed."""

        return False

    @property
    def dormant_subsystems(self) -> tuple[str, ...]:
        return (
            "b08_child_execution",
            "b09_tool_execution",
            "b12_web_execution",
            "provider_execution",
            "final_ledger_orchestration",
        )


__all__ = [
    "CONTEXT_AUTHORITY_REF",
    "CanonicalContextAuthority",
    "ExecutionSettingsMaterialization",
    "ManagementContextPolicyRegistry",
    "ManagementRouteRegistry",
    "ProductionCompositionError",
    "WorkbenchV2ProductionComposition",
]
