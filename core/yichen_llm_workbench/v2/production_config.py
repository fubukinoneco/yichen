from __future__ import annotations

import re
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType

from ..bootstrap_roots import WorkbenchRoots, verify_workbench_roots
from ..config_store import WorkbenchConfigStore, WorkbenchConfigStoreError
from ..contracts import (
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    RuntimeConfig,
    WorkbenchSettingsConfig,
)
from ..ocr import PP_OCR_MODEL_ID, default_ocr_execution_policy
from .admission import (
    AdmissionTaskSettingsSnapshot,
    TrustedOriginAuthenticator,
)
from .artifacts import (
    DeterministicEnvelopeProjector,
    OutputProjectorRegistry,
)
from .budget import (
    B06ConflictError,
    BudgetLimitVector,
    BudgetPolicySnapshot,
    ToolAttemptReservationProfile,
    aggregate_child_tranche_capacity,
    deterministic_child_tranche_from_step_limit,
    validate_child_enabled_budget_policy,
)
from .composition import (
    ManagementContextPolicyRegistry,
    ManagementRouteRegistry,
)
from .config import (
    ConfigError,
    WorkbenchV2Settings,
)
from .consultation import (
    ConsultationDeadlineDecision,
)
from .contracts import TaskOriginEnvelope, canonical_json_bytes, canonical_sha256
from .control_settings import ControlSettingsError, WorkbenchV2SettingsStore
from .credential_store import CredentialStoreError
from .effect_queue import DurableEffectClaimQueue
from .kernel import (
    KernelControlPlanePlan,
    KernelProviderRuntimePlan,
    KernelWebRuntimePlan,
)
from .main_agent import ModelSafeContextProjection, ModelSafeRegisteredProjection
from .managed_provider_wire import (
    MANAGED_PROVIDER_RESPONSE_SCHEMA_REF,
    managed_provider_response_schema_sha256,
)
from .management_catalog import (
    ManagedCatalogAuthority,
    ManagedCatalogError,
    ManagedCatalogSnapshot,
)
from .measurements import FRAMEWORK_BUDGET_DIMENSIONS
from .model_options import (
    CAPABILITY_PATTERN,
    ModelHealth,
    ModelOperation,
    ModelOption,
    ModelOptionCatalog,
    ModelOptionError,
    PrivateRouteBinding,
)
from .name_catalog import NameCatalog
from .provider_runtime import ProviderRuntimeRouteRegistration
from .provider_runtime_host import (
    ProviderRuntimeHost,
    ProviderRuntimeHostError,
    _prepare_provider_runtime_host,
)
from .provider_management import (
    ProviderCatalogSnapshot,
    ProviderChannelDraft,
    provider_model_option_ref,
)
from .standard_port_authority import (
    StandardControlPortEvidence,
    StandardPortAuthorityRegistry,
    StandardTaskPortEvidence,
)
from .standard_port_contracts import (
    StandardControlCallerGrant,
    StandardTaskCallerGrant,
)
from .steps import (
    CapabilityDisclosureSnapshot,
    FrozenRouteSnapshot,
    StepProjectionPolicyBaseline,
)
from .title_policy import (
    ManagedTaskPortTitlePolicy,
    ManagedTaskPortTitleResolver,
    TitleSourceKind,
)
from .tools.descriptors import (
    ToolAvailabilityState,
    UnifiedToolDescriptor,
)
from .tools.execution_gateway import (
    ToolBackendIdentityAuthority,
    ToolExecutionBackend,
)
from .tools.ocr_adapter import ManagedOcrProductionOwner
from .tools.data_chart import (
    DATA_CHART_DESCRIPTOR_REF, create_data_chart_tool_bundle,
    resolve_data_chart_program_root,
)
from .tools.child_coordination import (
    CHILD_COORDINATION_DESCRIPTOR_REF,
    create_child_coordination_tool_components,
)
from .tools.result_projection import default_tool_output_projection_policy
from .tools.registry import (
    ManagementToolRegistrySnapshot,
    UnifiedToolRegistry,
    task_port_tool_capability_sha256,
)
from .tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    create_web_tool_attempt_reservation_profiles,
    register_web_production_management_components,
)
from .web_management import (
    FrozenWebManagementSnapshot,
    WebManagementAvailability,
    WebManagementError,
)


LOCAL_MODEL_OPTION_PREFIX = "model:local."
V2_KERNEL_DATA_DIRECTORY = "v2_kernel"
V2_CONTROL_DIRECTORY = "v2_control"
DEFAULT_NON_WEB_TOOL_PROJECTOR_REF = "workbench:v2:deterministic-envelope"
DEFAULT_NON_WEB_TOOL_PROJECTOR_REVISION = 1
class ProductionConfigError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class WorkbenchV2ConfigurationState:
    settings_store: WorkbenchV2SettingsStore
    model_options: ModelOptionCatalog
    name_catalog: NameCatalog
    web_snapshot: FrozenWebManagementSnapshot

    @property
    def chat_configured(self) -> bool:
        reference = self.settings_store.load().default_main_model_ref
        if reference is None:
            return False
        try:
            return self.model_options.ensure_configurable(reference, role="chat").selectable
        except ModelOptionError:
            return False


@dataclass(frozen=True, slots=True)
class ManagedNonWebToolBundle:
    """Immutable management input for one sealed non-web tool catalog."""

    descriptors: tuple[UnifiedToolDescriptor, ...]
    attempt_reservation_profiles: tuple[ToolAttemptReservationProfile, ...]
    backends: Mapping[str, ToolExecutionBackend]
    backend_identity_authorities: Mapping[str, ToolBackendIdentityAuthority]

    def __post_init__(self) -> None:
        descriptors = self.descriptors
        if (
            type(descriptors) is not tuple
            or any(type(item) is not UnifiedToolDescriptor for item in descriptors)
        ):
            raise ProductionConfigError(
                "managed non-web tool bundle contains a foreign descriptor"
            )
        descriptor_refs = tuple(item.descriptor_ref for item in descriptors)
        descriptor_digests = tuple(
            item.descriptor_sha256 for item in descriptors
        )
        if (
            descriptor_refs != tuple(sorted(set(descriptor_refs)))
            or len(set(descriptor_digests)) != len(descriptor_digests)
            or any(
                ref in {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF}
                for ref in descriptor_refs
            )
        ):
            raise ProductionConfigError(
                "managed non-web tool descriptors are not a unique sealed catalog"
            )
        profiles = self.attempt_reservation_profiles
        if (
            type(profiles) is not tuple
            or any(
                type(item) is not ToolAttemptReservationProfile
                for item in profiles
            )
            or tuple(item.descriptor_ref for item in profiles)
            != descriptor_refs
        ):
            raise ProductionConfigError(
                "managed non-web tool profiles do not exactly cover the catalog"
            )
        for descriptor, profile in zip(descriptors, profiles, strict=True):
            if (
                profile.descriptor_sha256 != descriptor.descriptor_sha256
                or profile.cost_class_ref != descriptor.cost_class_ref
                or profile.rate_scope_ref != descriptor.rate_scope_ref
                or profile.retry_policy_ref != descriptor.retry_policy_ref
                or profile.timeout_ms != descriptor.timeout_ms
            ):
                raise ProductionConfigError(
                    "managed non-web tool profile differs from its descriptor"
                )
        if any(
            descriptor.output_projector_ref
            != DEFAULT_NON_WEB_TOOL_PROJECTOR_REF
            or descriptor.output_projector_revision
            != DEFAULT_NON_WEB_TOOL_PROJECTOR_REVISION
            for descriptor in descriptors
        ):
            raise ProductionConfigError(
                "managed non-web tool requires an unregistered output projector"
            )
        backends = dict(self.backends)
        authorities = dict(self.backend_identity_authorities)
        runnable = {
            descriptor.descriptor_ref: descriptor
            for descriptor in descriptors
            if descriptor.health.state
            not in {
                ToolAvailabilityState.DORMANT,
                ToolAvailabilityState.UNAVAILABLE,
            }
        }
        expected_authority_refs = {
            descriptor.origin.execution_authority_ref
            for descriptor in runnable.values()
        }
        if (
            set(backends) != set(runnable)
            or set(authorities) != expected_authority_refs
        ):
            raise ProductionConfigError(
                "managed non-web backend catalog does not exactly match its descriptors"
            )
        for descriptor_ref, descriptor in runnable.items():
            backend = backends[descriptor_ref]
            authority_ref = descriptor.origin.execution_authority_ref
            authority = authorities[authority_ref]
            verifier = getattr(authority, "verify_backend_identity", None)
            if (
                getattr(backend, "descriptor_ref", None) != descriptor_ref
                or any(
                    not callable(getattr(backend, operation, None))
                    for operation in ("query", "execute", "reconcile")
                )
                or getattr(authority, "authority_ref", None) != authority_ref
                or not callable(verifier)
            ):
                raise ProductionConfigError(
                    "managed non-web tool backend identity is incomplete"
                )
            try:
                verified = verifier(descriptor=descriptor, backend=backend)
            except Exception as error:
                raise ProductionConfigError(
                    "managed non-web tool backend identity verification failed"
                ) from error
            if verified is not True:
                raise ProductionConfigError(
                    "managed non-web tool backend differs from its descriptor"
                )
        object.__setattr__(self, "backends", MappingProxyType(backends))
        object.__setattr__(
            self,
            "backend_identity_authorities",
            MappingProxyType(authorities),
        )

    @classmethod
    def empty(cls) -> "ManagedNonWebToolBundle":
        return cls(
            descriptors=(),
            attempt_reservation_profiles=(),
            backends={},
            backend_identity_authorities={},
        )


def _merge_managed_non_web_tool_bundles(
    *bundles: ManagedNonWebToolBundle,
) -> ManagedNonWebToolBundle:
    descriptors: dict[str, UnifiedToolDescriptor] = {}
    profiles: dict[str, ToolAttemptReservationProfile] = {}
    backends: dict[str, ToolExecutionBackend] = {}
    authorities: dict[str, ToolBackendIdentityAuthority] = {}
    for bundle in bundles:
        if type(bundle) is not ManagedNonWebToolBundle:
            raise ProductionConfigError("managed non-web tool bundle is invalid")
        for descriptor in bundle.descriptors:
            if descriptor.descriptor_ref in descriptors:
                raise ProductionConfigError(
                    "managed non-web descriptor collision during assembly"
                )
            descriptors[descriptor.descriptor_ref] = descriptor
        for profile in bundle.attempt_reservation_profiles:
            if profile.descriptor_ref in profiles:
                raise ProductionConfigError(
                    "managed non-web profile collision during assembly"
                )
            profiles[profile.descriptor_ref] = profile
        for descriptor_ref, backend in bundle.backends.items():
            if descriptor_ref in backends:
                raise ProductionConfigError(
                    "managed non-web backend collision during assembly"
                )
            backends[descriptor_ref] = backend
        for authority_ref, authority in bundle.backend_identity_authorities.items():
            existing = authorities.get(authority_ref)
            if existing is not None and existing is not authority:
                raise ProductionConfigError(
                    "managed non-web authority collision during assembly"
                )
            authorities[authority_ref] = authority
    return ManagedNonWebToolBundle(
        descriptors=tuple(
            sorted(descriptors.values(), key=lambda item: item.descriptor_ref)
        ),
        attempt_reservation_profiles=tuple(
            sorted(profiles.values(), key=lambda item: item.descriptor_ref)
        ),
        backends=backends,
        backend_identity_authorities=authorities,
    )


@dataclass(frozen=True, slots=True)
class WorkbenchV2ProductionAssembly:
    composition: object
    effect_queue: DurableEffectClaimQueue | None
    provider_runtime_plan: KernelProviderRuntimePlan
    provider_routes: tuple[ProviderRuntimeRouteRegistration, ...]
    provider_runtime_host: ProviderRuntimeHost
    ocr_runtime_owner: ManagedOcrProductionOwner
    control_plane_plan: KernelControlPlanePlan
    managed_catalog_snapshot: ManagedCatalogSnapshot
    provider_catalog_snapshot: ProviderCatalogSnapshot
    standard_port_authority: StandardPortAuthorityRegistry
    web_management_snapshot: FrozenWebManagementSnapshot
    web_runtime_plan: KernelWebRuntimePlan
    tool_backends: Mapping[str, ToolExecutionBackend]
    tool_backend_identity_authorities: Mapping[
        str, ToolBackendIdentityAuthority
    ]
    task_evidence_by_name: Mapping[str, StandardTaskPortEvidence]
    control_evidence_by_name: Mapping[str, StandardControlPortEvidence]


class _FixedClock:
    __slots__ = ("_value",)

    def __init__(self, value: int) -> None:
        self._value = value

    def __call__(self) -> int:
        return self._value


class _ManagedActiveSlotProvider:
    __slots__ = ("_store",)

    def __init__(self, store: WorkbenchV2SettingsStore) -> None:
        self._store = store

    def __call__(self) -> int:
        return self._store.load().active_main_slots


class _RegisteredOriginAuthenticator:
    """Authenticate registered origins plus one optional trusted host family."""

    __slots__ = ("_host_authenticator", "_origins")

    def __init__(
        self,
        origins: tuple[TaskOriginEnvelope, ...],
        *,
        host_authenticator: TrustedOriginAuthenticator | None = None,
    ) -> None:
        by_digest: dict[str, TaskOriginEnvelope] = {}
        for origin in origins:
            digest = canonical_sha256(origin)
            existing = by_digest.get(digest)
            if existing is not None and existing != origin:
                raise ProductionConfigError("registered Task origins are ambiguous")
            by_digest[digest] = origin
        if not by_digest:
            raise ProductionConfigError("at least one registered Task origin is required")
        if host_authenticator is not None and not callable(
            getattr(host_authenticator, "authenticate", None)
        ):
            raise ProductionConfigError("trusted host origin authenticator is invalid")
        self._origins = MappingProxyType(by_digest)
        self._host_authenticator = host_authenticator

    def authenticate(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope:
        trusted = self._origins.get(canonical_sha256(origin))
        if trusted is not None and trusted == origin:
            return trusted
        if self._host_authenticator is None:
            raise ProductionConfigError("Task origin is not management-registered")
        return self._host_authenticator.authenticate(origin)


class _ConsultationReplyVerifier:
    __slots__ = ()

    def __call__(self, reply, consultation, view) -> bool:
        return bool(
            reply.request_id == consultation.request_id
            and reply.task_execution_id == view.execution_id
            and reply.origin == consultation.origin
        )


def _normalize_grants(
    grants: Mapping[str, object],
    *,
    expected_type: type,
    kind: str,
) -> dict[str, object]:
    if not isinstance(grants, Mapping) or not grants:
        raise ProductionConfigError(f"at least one standard {kind} grant is required")
    normalized: dict[str, object] = {}
    for name, grant in grants.items():
        if (
            not isinstance(name, str)
            or not name
            or name != name.strip()
            or len(name) > 128
            or any(ord(character) < 33 or ord(character) > 126 for character in name)
            or type(grant) is not expected_type
        ):
            raise ProductionConfigError(f"standard {kind} grant registration is invalid")
        normalized[name] = grant
    return {name: normalized[name] for name in sorted(normalized)}


def _packaged_config_dir(roots: WorkbenchRoots) -> Path:
    return (
        roots.resource_root
        / "core"
        / "yichen_llm_workbench"
        / "config"
    )


def _read_workbench_preferences(roots: WorkbenchRoots) -> tuple[RuntimeConfig, WorkbenchSettingsConfig]:
    try:
        packaged = _packaged_config_dir(roots)
        personal = WorkbenchConfigStore(roots.data_root / "config", packaged)
        defaults = WorkbenchConfigStore(packaged, packaged)
        runtime_source = personal if personal.runtime_path.is_file() else defaults
        settings_source = personal if personal.settings_path.is_file() else defaults
        return runtime_source.load_runtime(), settings_source.load_settings()
    except WorkbenchConfigStoreError as error:
        raise ProductionConfigError("Workbench runtime or model preferences are invalid") from error


def _model_option_ref(channel_id: str, model_id: str) -> str:
    return provider_model_option_ref(channel_id, model_id)


def _private_bindings(
    host: ProviderRuntimeHost,
    channels: tuple[ChannelConfig, ...],
    snapshot: ProviderCatalogSnapshot,
) -> dict[str, PrivateRouteBinding]:
    bindings: dict[str, PrivateRouteBinding] = {}
    projections = {item.channel.channel_id: item for item in snapshot.channels}
    for channel in sorted(channels, key=lambda item: item.channel_id):
        projection = projections.get(channel.channel_id)
        if projection is None:
            raise ProductionConfigError("provider channel is absent from its Beichen snapshot")
        credential = projection.credential
        credential_ref = None if credential is None else credential.credential_ref
        credential_generation = 0 if credential is None else credential.generation
        for model in sorted(channel.models, key=lambda item: item.model_id):
            try:
                fingerprint = host.route_definition_fingerprint(channel, model)
            except ProviderRuntimeHostError as error:
                raise ProductionConfigError(
                    "the managed provider route definition could not be frozen"
                ) from error
            model_ref = _model_option_ref(channel.channel_id, model.model_id)
            if model_ref in bindings:
                raise ProductionConfigError("managed provider model route is ambiguous")
            bindings[model_ref] = PrivateRouteBinding(
                channel_id=channel.channel_id,
                provider_id=channel.provider_id,
                model_id=model.model_id,
                adapter_id=channel.adapter,
                definition_fingerprint=fingerprint,
                credential_ref=credential_ref,
                credential_generation=credential_generation,
            )
    return bindings


def prepare_provider_catalog_publication(assembly, expected_snapshot, *, shared_candidate=None):
    """Materialize just provider definitions, without opening OCR or a kernel."""
    cache = assembly.composition.shared_channel_cache
    shared_catalog = cache.providers if shared_candidate is None else shared_candidate
    snapshot = shared_catalog.snapshot()
    if snapshot != expected_snapshot:
        raise ProductionConfigError("provider catalog changed before publication")
    channels = shared_catalog.physical_channels()
    if not channels:
        return ChannelsConfig(), (), _configuration_model_options(snapshot)
    plan = assembly.provider_runtime_plan
    configuration = (ChannelsConfig.model_construct(channels=list(channels)) if shared_catalog.furnace is not None
                     else ChannelsConfig(channels=list(channels)))
    host = _prepare_provider_runtime_host(
        data_root=assembly.composition.data_root,
        resource_root=plan.resource_root, model_asset_root=plan.model_asset_root,
        runtime_config=plan.runtime_config,
        channels_config=configuration,
        shared_channel_catalog=shared_catalog,
    )
    try:
        bindings = _private_bindings(host, channels, snapshot)
        options = _model_catalog(channels, bindings, catalog_revision=snapshot.catalog_revision)
        settings = assembly.composition.settings_store.load()
        settings_snapshot = AdmissionTaskSettingsSnapshot.from_settings(settings)
        registrations = tuple(
            ProviderRuntimeRouteRegistration(
                route=_route_for_model(
                    model=model, binding=bindings[_model_option_ref(channel.channel_id, model.model_id)],
                    settings=settings,
                    admission_task_settings_sha256=settings_snapshot.snapshot_sha256,
                    tool_catalog_sha256=assembly.composition.tool_registry.management_snapshot.registry_sha256,
                ),
                private_route_binding=bindings[_model_option_ref(channel.channel_id, model.model_id)],
                furnace_catalog_revision=shared_catalog.furnace_catalog_revision(),
            )
            for channel in channels for model in channel.models
            if _model_option_ref(channel.channel_id, model.model_id) in bindings
        )
        host.bind_routes(registrations)
        return configuration, registrations, options
    finally:
        host._dispose_prepared()


def _model_option_label(model: str, channel: str | None, ordinal: int) -> str:
    def shorten(value: str, limit: int) -> str:
        if len(value) <= limit:
            return value
        left = (limit - 3) // 2
        return value[:left] + "..." + value[-(limit - 3 - left):]

    suffix = "" if ordinal == 1 else f" ({ordinal})"
    available = 160 - len(suffix)
    if channel is None:
        return shorten(model, available) + suffix
    available -= 3  # space and brackets around the registered channel
    channel_width = min(len(channel), max(available // 2, available - len(model)))
    return f"{shorten(model, available - channel_width)} [{shorten(channel, channel_width)}]{suffix}"


def _model_catalog(
    channels: tuple[ChannelConfig | ProviderChannelDraft, ...],
    bindings: Mapping[str, PrivateRouteBinding],
    *,
    catalog_revision: int,
) -> ModelOptionCatalog:
    candidates = tuple(
        (channel, model, _model_option_ref(channel.channel_id, model.model_id))
        for channel in sorted(channels, key=lambda item: item.channel_id)
        for model in sorted(channel.models, key=lambda item: item.model_id)
        if _model_option_ref(channel.channel_id, model.model_id) in bindings
    )
    display_counts: dict[str, int] = {}
    for _channel, model, _model_ref in candidates:
        display_counts[model.provider_model.casefold()] = (
            display_counts.get(model.provider_model.casefold(), 0) + 1
        )
    options: list[ModelOption] = []
    used_labels: set[str] = set()
    next_ordinals: dict[str, int] = {}
    for channel, model, model_ref in candidates:
        binding = bindings[model_ref]
        operations = (ModelOperation.IMAGE_UNDERSTANDING,) if (
            channel.channel_role == "vision" and not getattr(channel, "furnace_selection", False)) else tuple(
            sorted(
                (ModelOperation(operation.value) for operation in model.operations),
                key=lambda operation: operation.value,
            )
        )
        source = (channel.channel_id if getattr(channel, "furnace_selection", False)
                  or display_counts[model.provider_model.casefold()] > 1 else None)
        label = _model_option_label(model.provider_model, source, 1)
        family = label.casefold()
        display_name = label
        ordinal = next_ordinals.get(family, 2)
        while display_name.casefold() in used_labels:
            display_name = _model_option_label(model.provider_model, source, ordinal)
            ordinal += 1
        next_ordinals[family] = ordinal
        used_labels.add(display_name.casefold())
        options.append(
            ModelOption(
                model_option_ref=model_ref,
                display_name=display_name,
                operations=operations,
                # Owner metadata can include display tags such as BCP-47 locales.
                # Only canonical capability IDs belong in selectable options;
                # never reinterpret a descriptive tag as execution authority.
                capabilities=tuple(sorted({capability for capability in model.capabilities
                    if re.fullmatch(CAPABILITY_PATTERN, capability) is not None} | (
                    {"structured_output"} if binding.reviewer_only else set()
                ))),
                enabled=True,
                health=ModelHealth.HEALTHY,
                fallback_model_option_refs=(),
                private_route_binding=binding,
            )
        )
    return ModelOptionCatalog(
        catalog_revision=catalog_revision,
        catalog_version="workbench-managed-provider.v2",
        source="Workbench managed provider catalog",
        options=tuple(options),
    )


def _configuration_model_options(snapshot: ProviderCatalogSnapshot) -> ModelOptionCatalog:
    """Project selectable configuration without creating a provider runtime.

    These bindings intentionally have no execution fingerprint. Full production
    assembly still freezes and validates runtime bindings before Task admission.
    """
    rows = tuple(item for item in snapshot.channels if item.channel.enabled and (
        item.credential is None or item.credential.credential_present))
    bindings = {
        provider_model_option_ref(item.channel.channel_id, model.model_id): PrivateRouteBinding(
            channel_id=item.channel.channel_id, provider_id=item.channel.provider_id, model_id=model.model_id,
            adapter_id=item.channel.adapter, credential_ref=None if item.credential is None else item.credential.credential_ref,
            credential_generation=0 if item.credential is None else item.credential.generation,
        )
        for item in rows for model in item.channel.models
    }
    return _model_catalog(tuple(item.channel for item in rows), bindings, catalog_revision=snapshot.catalog_revision)


def prepare_workbench_v2_configuration(*, roots: WorkbenchRoots) -> WorkbenchV2ConfigurationState:
    """Freeze the original settings owner and the read-only Beichen channel view."""
    verify_workbench_roots(roots)
    if roots._channel_cache is None:
        raise ProductionConfigError("the Beichen channel cache owner is not installed")
    _read_workbench_preferences(roots)
    control_root = roots.data_root / V2_CONTROL_DIRECTORY
    try:
        providers = roots._channel_cache.providers
        snapshot = providers.snapshot()
        web_snapshot = roots._channel_cache.web.freeze_snapshot()
        options = _configuration_model_options(snapshot)
        store = WorkbenchV2SettingsStore(control_root, require_canonical_model_choices=True)
        # Staged startup can finish before the native Furnace route is bound.
        awaiting_catalog = providers.furnace is not None and providers.furnace_catalog_revision() is None
        store.initialize(
            _bundled_approval_catalog=None if awaiting_catalog else options,
            _awaiting_first_furnace_catalog=awaiting_catalog,
        )
        names = NameCatalog.load_managed()
    except (ConfigError, WebManagementError, CredentialStoreError) as error:
        raise ProductionConfigError("the managed V2 configuration is invalid") from error
    return WorkbenchV2ConfigurationState(store, options, names, web_snapshot)


def validate_workbench_v2_production_settings(
    settings: WorkbenchV2Settings,
    catalog: ModelOptionCatalog,
) -> None:
    """Prove that persisted settings can seed a production kernel."""

    if settings.default_main_model_ref is None:
        raise ProductionConfigError("the default MainAgent model is not configured")
    try:
        catalog.ensure_configurable(settings.default_main_model_ref, role="chat")
        for reference in settings.allowed_child_model_refs:
            catalog.ensure_configurable(reference, role="chat")
        for role, reference in settings.role_default_model_refs.as_mapping().items():
            if reference is not None:
                catalog.ensure_configurable(reference, role=role)
    except Exception as error:
        raise ProductionConfigError(
            "Workbench v2 settings reference an unavailable managed model"
        ) from error


def _route_for_model(
    *,
    model: ModelSpec,
    binding: PrivateRouteBinding,
    settings: WorkbenchV2Settings,
    admission_task_settings_sha256: str,
    tool_catalog_sha256: str,
) -> FrozenRouteSnapshot:
    model_ref = _model_option_ref(binding.channel_id, model.model_id)
    capability_material = {
        "kind": "workbench.managed-provider-capability.v1",
        "model_option_ref": model_ref,
        "model_capabilities": sorted(model.capabilities),
        "allowed_tool_refs": [],
        "tool_catalog_sha256": tool_catalog_sha256,
    }
    return FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=settings.revision,
        admission_task_settings_sha256=admission_task_settings_sha256,
        model_option_ref=model_ref,
        reasoning_option_ref=settings.default_reasoning_option_ref,
        provider_ref=binding.provider_id,
        private_route_fingerprint=binding.fingerprint(),
        credential_ref=binding.credential_ref,
        credential_generation=binding.credential_generation,
        configured_target_context_tokens=settings.compression_target_tokens,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256=canonical_sha256(capability_material),
            tool_catalog_sha256=tool_catalog_sha256,
            allowed_tool_refs=(),
            disclosed_tool_refs=(),
            disclosure_revision=1,
        ),
    )


def _task_port_route(
    *,
    model_route: FrozenRouteSnapshot,
    task_port_ref: str,
    tool_snapshot: ManagementToolRegistrySnapshot,
    descriptor_refs: tuple[str, ...],
) -> FrozenRouteSnapshot:
    registered = {
        descriptor.descriptor_ref: descriptor
        for descriptor in tool_snapshot.descriptors
    }
    selected = tuple(registered[ref] for ref in descriptor_refs)
    capability = CapabilityDisclosureSnapshot(
        capability_envelope_sha256=task_port_tool_capability_sha256(
            task_port_ref=task_port_ref,
            management_registry_sha256=tool_snapshot.registry_sha256,
            descriptors=selected,
        ),
        tool_catalog_sha256=tool_snapshot.registry_sha256,
        allowed_tool_refs=descriptor_refs,
        disclosed_tool_refs=(),
        disclosure_revision=1,
    )
    values = model_route.model_dump(mode="json")
    values["capability"] = capability.model_dump(mode="json")
    return FrozenRouteSnapshot.model_validate_json(canonical_json_bytes(values))


def _normalize_task_port_tool_refs(
    *,
    task_port_refs: tuple[str, ...],
    tool_snapshot: ManagementToolRegistrySnapshot,
    requested: Mapping[str, tuple[str, ...]] | None,
) -> dict[str, tuple[str, ...]]:
    source = dict(requested or {})
    known_ports = frozenset(task_port_refs)
    if any(port_ref not in known_ports for port_ref in source):
        raise ProductionConfigError(
            "Task-port tool policy names an unregistered Task port"
        )
    registered = {
        descriptor.descriptor_ref: descriptor
        for descriptor in tool_snapshot.descriptors
    }
    normalized: dict[str, tuple[str, ...]] = {}
    for task_port_ref in task_port_refs:
        descriptor_refs = source.get(task_port_ref, ())
        if (
            type(descriptor_refs) is not tuple
            or descriptor_refs != tuple(sorted(set(descriptor_refs)))
        ):
            raise ProductionConfigError(
                "Task-port tool refs must be a sorted unique tuple"
            )
        if any(
            ref in {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF}
            for ref in descriptor_refs
        ):
            raise ProductionConfigError(
                "W04 Task-port policy cannot pre-disclose web tools"
            )
        selected = tuple(registered.get(ref) for ref in descriptor_refs)
        if any(descriptor is None for descriptor in selected):
            raise ProductionConfigError(
                "Task-port tool policy names an unregistered descriptor"
            )
        if any(
            descriptor.health.state
            in {
                ToolAvailabilityState.DORMANT,
                ToolAvailabilityState.UNAVAILABLE,
            }
            for descriptor in selected
            if descriptor is not None
        ):
            raise ProductionConfigError(
                "Task-port tool policy selected a dormant descriptor"
            )
        normalized[task_port_ref] = descriptor_refs
    return normalized


def _normalize_task_port_web_enabled(
    *,
    task_port_refs: tuple[str, ...],
    requested: Mapping[str, bool] | None,
) -> dict[str, bool]:
    source = dict(requested or {})
    known_ports = frozenset(task_port_refs)
    if any(port_ref not in known_ports for port_ref in source):
        raise ProductionConfigError(
            "Task-port web policy names an unregistered Task port"
        )
    if any(type(enabled) is not bool for enabled in source.values()):
        raise ProductionConfigError("Task-port web policy must contain booleans")
    return {
        task_port_ref: source.get(task_port_ref, True)
        for task_port_ref in task_port_refs
    }


def _register_non_web_result_projector(
    *,
    projector_registry: OutputProjectorRegistry,
    descriptors: tuple[UnifiedToolDescriptor, ...],
) -> None:
    if not descriptors:
        return
    projector_registry.register(
        projector_ref=DEFAULT_NON_WEB_TOOL_PROJECTOR_REF,
        projector_revision=DEFAULT_NON_WEB_TOOL_PROJECTOR_REVISION,
        projector=DeterministicEnvelopeProjector(),
        policy=default_tool_output_projection_policy(),
    )


def _context_policy(
    *,
    settings_revision: int,
    admission_task_settings_sha256: str,
    system_instructions: str,
    task_port_ref: str,
    capability: CapabilityDisclosureSnapshot,
) -> StepProjectionPolicyBaseline:
    system = {"instructions": system_instructions}
    task = {
        "instructions": (
            "Complete only the active durable PlanItem and satisfy its frozen "
            "acceptance criteria."
        )
    }
    output_schema_sha256 = managed_provider_response_schema_sha256()
    projection_schema = {
        "schema": "workbench.canonical-context-projection.v1",
        "artifact_first": True,
    }
    tool_policy = {
        "kind": "workbench.task-port-tool-policy.v1",
        "task_port_ref": task_port_ref,
        "management_registry_sha256": capability.tool_catalog_sha256,
        "capability_envelope_sha256": capability.capability_envelope_sha256,
        "allowed_tool_refs": list(capability.allowed_tool_refs),
    }
    tool_policy_sha256 = canonical_sha256(tool_policy)
    return StepProjectionPolicyBaseline.create(
        settings_revision=settings_revision,
        admission_task_settings_sha256=admission_task_settings_sha256,
        tool_policy_ref=(
            "tool-policy:task-port."
            + tool_policy_sha256[:48]
        ),
        tool_policy_sha256=tool_policy_sha256,
        system_policy_ref="prompt:workbench-system.v1",
        system_policy_content=system,
        system_policy_sha256=canonical_sha256(system),
        task_policy_ref="prompt:workbench-active-plan-item.v1",
        task_policy_content=task,
        task_policy_sha256=canonical_sha256(task),
        output_schema_ref=MANAGED_PROVIDER_RESPONSE_SCHEMA_REF,
        output_schema_sha256=output_schema_sha256,
        projection_schema_ref="projection-schema:workbench-context.v1",
        projection_schema_sha256=canonical_sha256(projection_schema),
        registered_projection_ref="projection:workbench-provider-proposal.v1",
        registered_projection_schema_sha256=canonical_sha256(
            ModelSafeRegisteredProjection.model_json_schema()
        ),
        context_projection_ref="projection:workbench-context.v1",
        context_projection_schema_sha256=canonical_sha256(
            ModelSafeContextProjection.model_json_schema()
        ),
        context_revision=0,
    )


def _budget_policy(
    settings_revision: int,
    admission_task_settings_sha256: str,
    *,
    child_slots_per_main: int,
    management_tool_registry_sha256: str,
    tool_attempt_profiles: tuple[ToolAttemptReservationProfile, ...],
) -> BudgetPolicySnapshot:
    hard = BudgetLimitVector.from_overrides(
        wall_time_ms=86_400_000,
        active_time_ms=43_200_000,
        tool_cost_units=100_000,
        search_queries=10_000,
        page_reads=20_000,
        site_rate_units=20_000,
        model_retries=1_000,
        tool_retries=1_000,
        protocol_corrections=1_000,
        main_lease_ms=86_400_000,
        child_lease_ms=86_400_000,
        artifact_bytes=2_147_483_648,
        model_projection_bytes=536_870_912,
        ui_projection_bytes=536_870_912,
        step_working_set_bytes=1_073_741_824,
        database_write_bytes=1_073_741_824,
    )
    step = BudgetLimitVector.from_overrides(
        wall_time_ms=1_800_000,
        active_time_ms=1_800_000,
        model_retries=2,
        protocol_corrections=4,
        main_lease_ms=1_800_000,
        artifact_bytes=64 * 1_048_576,
        model_projection_bytes=16 * 1_048_576,
        ui_projection_bytes=16 * 1_048_576,
        step_working_set_bytes=128 * 1_048_576,
        database_write_bytes=64 * 1_048_576,
    )
    peak_tool_attempt = BudgetLimitVector.from_overrides(
        **{
            field: max(
                (getattr(profile.reservation, field) for profile in tool_attempt_profiles),
                default=0,
            )
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    initial = BudgetLimitVector.from_overrides(
        **{
            field: min(
                getattr(hard, field),
                getattr(step, field) * 4 + getattr(peak_tool_attempt, field),
            )
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    continuation = BudgetLimitVector.from_overrides(
        **{
            field: min(
                getattr(hard, field),
                getattr(step, field) * 2 + getattr(peak_tool_attempt, field),
            )
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    if type(child_slots_per_main) is not int or child_slots_per_main < 0:
        raise ProductionConfigError("the managed Child slot capacity is invalid")
    if child_slots_per_main > 0:
        child = aggregate_child_tranche_capacity(
            deterministic_child_tranche_from_step_limit(step),
            count=child_slots_per_main,
        )
        if any(
            getattr(child, field) > getattr(hard, field)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        ):
            raise ProductionConfigError(
                "the managed Child slot capacity exceeds the root hard envelope"
            )
        continuation = continuation.model_copy(
            update={
                field: max(
                    getattr(continuation, field),
                    getattr(child, field),
                )
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )
    closure = BudgetLimitVector.from_overrides(
        wall_time_ms=60_000,
        active_time_ms=60_000,
        artifact_bytes=8 * 1_048_576,
        database_write_bytes=8 * 1_048_576,
    )
    policy = BudgetPolicySnapshot.create(
        policy_ref="policy:workbench-root-budget.v1",
        settings_revision=settings_revision,
        admission_task_settings_sha256=admission_task_settings_sha256,
        hard_limits=hard,
        initial_soft_tranche=initial,
        maximum_step_attempt_reservation=step,
        maximum_continuation_tranche=continuation,
        closure_tranche=closure,
        minimum_marginal_value_bps=500,
        soft_warning_remaining_bps=1_000,
        fuse_on_unknown_dimensions=(),
        management_tool_registry_sha256=management_tool_registry_sha256,
        tool_attempt_profiles=tool_attempt_profiles,
    )
    try:
        return validate_child_enabled_budget_policy(
            policy,
            child_slots_per_main=child_slots_per_main,
        )
    except B06ConflictError as error:
        raise ProductionConfigError(
            "the managed Child tranche cannot fit the root continuation policy"
        ) from error


def _beichen_consultation_policies(
    grants: Mapping[str, StandardTaskCallerGrant],
) -> dict[str, ConsultationDeadlineDecision]:
    task_ports = {
        task_port_ref
        for grant in grants.values()
        if grant.origin.beichen_consultation_allowed
        for task_port_ref in grant.allowed_task_port_refs
    }
    return {
        task_port_ref: ConsultationDeadlineDecision(
            reply_window_ms=24 * 60 * 60 * 1_000,
            on_timeout="block_with_evidence",
            default_resolution_summary=(
                "The authenticated Beichen consultation did not receive a reply "
                "before its managed deadline."
            ),
            policy_ref="policy:beichen-consultation-24h.v1",
        )
        for task_port_ref in sorted(task_ports)
    }


def assemble_workbench_v2_production_config(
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
    _native_module_task_port_ref: str | None = None,
) -> WorkbenchV2ProductionAssembly:
    rollback: list[tuple[str, Callable[[], None]]] = []
    try:
        assembly = _assemble_workbench_v2_production_config(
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
            _rollback=rollback,
        )
    except BaseException as error:
        cleanup_failures: list[str] = []
        for label, cleanup in reversed(rollback):
            try:
                cleanup()
            except Exception as cleanup_error:
                cleanup_failures.append(
                    f"{label}:{type(cleanup_error).__name__}"
                )
        if cleanup_failures:
            error.add_note(
                "production assembly rollback failures: "
                + ", ".join(cleanup_failures)
            )
        raise
    rollback.clear()
    return assembly


def _assemble_workbench_v2_production_config(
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
    _native_module_task_port_ref: str | None = None,
    _rollback: list[tuple[str, Callable[[], None]]],
) -> WorkbenchV2ProductionAssembly:
    """Build one sealed production graph for the selected managed chat route."""

    verify_workbench_roots(roots)
    cache = roots._channel_cache
    if cache is None:
        raise ProductionConfigError("the Beichen channel cache owner is not installed")
    if (
        expected_managed_catalog_snapshot is not None
        and type(expected_managed_catalog_snapshot) is not ManagedCatalogSnapshot
    ):
        raise ProductionConfigError("expected managed catalog snapshot is invalid")
    normalized_tasks = _normalize_grants(
        task_callers,
        expected_type=StandardTaskCallerGrant,
        kind="Task",
    )
    normalized_controls = _normalize_grants(
        control_callers,
        expected_type=StandardControlCallerGrant,
        kind="Control",
    )
    task_grants = {
        name: grant for name, grant in normalized_tasks.items()
        if type(grant) is StandardTaskCallerGrant
    }
    control_grants = {
        name: grant for name, grant in normalized_controls.items()
        if type(grant) is StandardControlCallerGrant
    }
    task_port_refs = tuple(
        sorted(
            {
                task_port_ref
                for grant in task_grants.values()
                for task_port_ref in grant.allowed_task_port_refs
            }
        )
    )
    if not task_port_refs:
        raise ProductionConfigError("standard Task grants expose no Task port")
    if _native_module_task_port_ref is not None:
        from .sidecar_runtime import SIDECAR_MODULE_TASK_PORT_REF

        if (_native_module_task_port_ref != SIDECAR_MODULE_TASK_PORT_REF
                or _native_module_task_port_ref in task_port_refs or trusted_host_origin_authenticator is None):
            raise ProductionConfigError("the native Module Task route must not have a standard port grant")
        # Only a policy/template: the supervised Module authority issues the
        # exact caller dynamically. This never publishes a Task port handle.
        task_port_refs = tuple(sorted((*task_port_refs, _native_module_task_port_ref)))
        task_port_non_web_tool_refs = {**dict(task_port_non_web_tool_refs or {}), _native_module_task_port_ref: ()}
        task_port_web_enabled = {_native_module_task_port_ref: False, **dict(task_port_web_enabled or {})}
    caller_tool_bundle = (
        ManagedNonWebToolBundle.empty()
        if managed_non_web_tools is None
        else managed_non_web_tools
    )
    if type(caller_tool_bundle) is not ManagedNonWebToolBundle:
        raise ProductionConfigError("managed non-web tool bundle is invalid")

    runtime_config, preferences = _read_workbench_preferences(roots)
    kernel_data_root = roots.data_root / V2_KERNEL_DATA_DIRECTORY
    control_root = roots.data_root / V2_CONTROL_DIRECTORY
    try:
        managed_catalog_snapshot = ManagedCatalogAuthority(
            roots.data_root
        ).initialize()
    except ManagedCatalogError as error:
        raise ProductionConfigError(
            "production managed Tool/Skill/MCP catalog could not be frozen"
        ) from error
    if (
        expected_managed_catalog_snapshot is not None
        and managed_catalog_snapshot != expected_managed_catalog_snapshot
    ):
        raise ProductionConfigError(
            "production managed catalog changed after runtime materialization"
        )
    checked_at = (
        time.time_ns() // 1_000_000
        if checked_at_unix_ms is None
        else checked_at_unix_ms
    )
    if type(checked_at) is not int or checked_at < 0:
        raise ProductionConfigError("managed registry time is invalid")
    try:
        web_management_snapshot = cache.web.freeze_snapshot()
    except WebManagementError as error:
        raise ProductionConfigError(
            "production web management snapshot could not be frozen"
        ) from error
    managed_provider_channels = cache.providers.physical_channels()
    provider_catalog_snapshot = cache.providers.snapshot()
    provider_channels = (ChannelsConfig.model_construct(channels=list(managed_provider_channels))
        if cache.providers.furnace is not None else ChannelsConfig(channels=list(managed_provider_channels)))
    try:
        ocr_owner = ManagedOcrProductionOwner.prepare(
            roots=roots,
            credential_root=control_root / "ocr_model_credentials",
            pp_policy=default_ocr_execution_policy(PP_OCR_MODEL_ID),
            checked_at_unix_ms=max(1, checked_at),
        )
    except Exception as error:
        raise ProductionConfigError(
            "production OCR management snapshot could not be frozen"
        ) from error
    _rollback.append(("ocr", ocr_owner.stop))
    # Keep ownership cleanup registered before converting the frozen OCR
    # components into the shared catalog.  In particular, merge collisions
    # must retain their original ProductionConfigError for callers.
    ocr_bundle = ocr_owner.components.to_managed_non_web_tool_bundle()
    child_coordination = create_child_coordination_tool_components(
        checked_at_unix_ms=max(1, checked_at)
    )
    child_coordination_bundle = ManagedNonWebToolBundle(
        descriptors=(child_coordination.descriptor,),
        attempt_reservation_profiles=(child_coordination.profile,),
        backends={
            child_coordination.descriptor.descriptor_ref:
                child_coordination.backend,
        },
        backend_identity_authorities={
            child_coordination.authority.authority_ref:
                child_coordination.authority,
        },
    )
    tool_bundle = _merge_managed_non_web_tool_bundles(
        caller_tool_bundle,
        child_coordination_bundle,
        ocr_bundle,
        create_data_chart_tool_bundle(
            checked_at_unix_ms=checked_at,
            program_root=resolve_data_chart_program_root(roots.resource_root),
            data_root=kernel_data_root,
        ),
    )
    fixed_clock = _FixedClock(checked_at)
    tool_registry = UnifiedToolRegistry(clock=fixed_clock)
    projector_registry = OutputProjectorRegistry()
    from .provider_work_products import register_provider_work_product_projector

    register_provider_work_product_projector(projector_registry)
    web_descriptors = register_web_production_management_components(
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        checked_at_unix_ms=checked_at,
        health_state=(
            ToolAvailabilityState.AVAILABLE
            if web_management_snapshot.availability
            is WebManagementAvailability.AVAILABLE
            else ToolAvailabilityState.DORMANT
        ),
        health_reason=(
            None
            if web_management_snapshot.availability
            is WebManagementAvailability.AVAILABLE
            else "llm.workbench.v2.web.required_credential_missing"
        ),
    )
    for descriptor in tool_bundle.descriptors:
        tool_registry.register_management_descriptor(descriptor)
    _register_non_web_result_projector(
        projector_registry=projector_registry,
        descriptors=tool_bundle.descriptors,
    )
    tool_snapshot = tool_registry.seal_management_registry()
    tool_attempt_profiles = tuple(
        sorted(
            (
                *create_web_tool_attempt_reservation_profiles(web_descriptors),
                *tool_bundle.attempt_reservation_profiles,
            ),
            key=lambda item: item.descriptor_ref,
        )
    )
    if tuple(item.descriptor_ref for item in tool_attempt_profiles) != tuple(
        item.descriptor_ref for item in tool_snapshot.descriptors
    ):
        raise ProductionConfigError(
            "Tool Attempt profiles do not exactly cover the sealed registry"
        )
    task_port_non_web_tools = _normalize_task_port_tool_refs(
        task_port_refs=task_port_refs,
        tool_snapshot=tool_snapshot,
        requested=task_port_non_web_tool_refs,
    )
    web_enabled_by_task_port = _normalize_task_port_web_enabled(
        task_port_refs=task_port_refs,
        requested=task_port_web_enabled,
    )
    available_web_refs = (
        tuple(sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF)))
        if expose_managed_web_tools
        and web_management_snapshot.availability
        is WebManagementAvailability.AVAILABLE
        else ()
    )
    task_port_tools = {
        task_port_ref: tuple(
            sorted(set(
                (
                    *task_port_non_web_tools[task_port_ref],
                    CHILD_COORDINATION_DESCRIPTOR_REF,
                    DATA_CHART_DESCRIPTOR_REF,
                    *available_web_refs,
                )
                if web_enabled_by_task_port[task_port_ref]
                else (
                    *task_port_non_web_tools[task_port_ref],
                    CHILD_COORDINATION_DESCRIPTOR_REF,
                    DATA_CHART_DESCRIPTOR_REF,
                )
            ))
        )
        for task_port_ref in task_port_refs
    }
    if _native_module_task_port_ref is not None:
        # Public search and reading do not grant a Module any of the
        # non-web defaults. Private tools still require an exact task loan.
        task_port_tools[_native_module_task_port_ref] = (
            available_web_refs
            if web_enabled_by_task_port[_native_module_task_port_ref]
            else ()
        )
    projector_registry.seal()
    provider_plan = KernelProviderRuntimePlan(
        runtime_config=runtime_config,
        channels_config=provider_channels,
        resource_root=str(roots.resource_root),
        model_asset_root=(
            str(roots.model_asset_root)
            if roots.model_asset_root is not None
            else None
        ),
    )
    provider_host = _prepare_provider_runtime_host(
        data_root=kernel_data_root,
        resource_root=roots.resource_root,
        model_asset_root=roots.model_asset_root,
        runtime_config=runtime_config,
        channels_config=provider_channels,
        shared_channel_catalog=cache.providers,
    )
    _rollback.append(("provider", provider_host._dispose_prepared))
    bindings = _private_bindings(provider_host, managed_provider_channels, provider_catalog_snapshot)
    model_catalog = _model_catalog(
        managed_provider_channels,
        bindings,
        catalog_revision=provider_catalog_snapshot.catalog_revision,
    )
    settings_store = WorkbenchV2SettingsStore(control_root, require_canonical_model_choices=True)
    try:
        settings = settings_store.load()
    except ControlSettingsError as error:
        raise ProductionConfigError(
            "the managed V2 model settings are unavailable"
        ) from error
    model_catalog.ensure_configurable(settings.default_main_model_ref, role="chat")
    initial_task_settings = AdmissionTaskSettingsSnapshot.from_settings(settings)

    model_by_ref = {
        _model_option_ref(channel.channel_id, model.model_id): model
        for channel in managed_provider_channels
        for model in channel.models
    }
    routes_by_model_ref: dict[str, FrozenRouteSnapshot] = {}
    provider_routes: list[ProviderRuntimeRouteRegistration] = []
    for model_ref in sorted(bindings):
        model = model_by_ref.get(model_ref)
        if model is None:
            raise ProductionConfigError("provider binding has no registered model")
        binding = bindings[model_ref]
        route = _route_for_model(
            model=model,
            binding=binding,
            settings=settings,
            admission_task_settings_sha256=(
                initial_task_settings.snapshot_sha256
            ),
            tool_catalog_sha256=tool_snapshot.registry_sha256,
        )
        routes_by_model_ref[route.model_option_ref] = route
        provider_routes.append(
            ProviderRuntimeRouteRegistration(
                route=route,
                private_route_binding=binding,
                furnace_catalog_revision=cache.providers.furnace_catalog_revision(),
            )
        )
    sealed_provider_routes = tuple(provider_routes)
    try:
        provider_host.bind_routes(sealed_provider_routes)
    except ProviderRuntimeHostError as error:
        raise ProductionConfigError(
            "the managed local provider routes could not be sealed"
        ) from error
    main_route = routes_by_model_ref.get(settings.default_main_model_ref)
    if main_route is None:
        raise ProductionConfigError("the default MainAgent route is not registered")
    reviewer_refs = {option.model_option_ref for option in model_catalog.options if option.private_route_binding.reviewer_only}

    name_catalog = NameCatalog.load_managed()
    title_resolver = ManagedTaskPortTitleResolver(
        tuple(
            ManagedTaskPortTitlePolicy(
                task_port_ref=task_port_ref,
                title_source_policy_ref=(
                    "title-policy:goal."
                    + canonical_sha256(task_port_ref)[:32]
                ),
                title_policy_version="natural-sentence-v1",
                source_kind=TitleSourceKind.GOAL,
            )
            for task_port_ref in task_port_refs
        )
    )
    # Capacity is independent of selecting a Child model. An empty allowlist
    # grants no route, but can be explicitly filled through Control later.
    managed_child_slots = settings.child_slots_per_main
    budget_policy = _budget_policy(
        settings.revision,
        initial_task_settings.snapshot_sha256,
        child_slots_per_main=managed_child_slots,
        management_tool_registry_sha256=tool_snapshot.registry_sha256,
        tool_attempt_profiles=tool_attempt_profiles,
    )

    def child_budget_preflight(candidate: WorkbenchV2Settings) -> None:
        validate_child_enabled_budget_policy(
            budget_policy,
            child_slots_per_main=(
                candidate.child_slots_per_main
                if candidate.allowed_child_model_refs
                else 0
            ),
        )

    child_budget_preflight(settings)
    task_port_routes = {
        task_port_ref: _task_port_route(
            model_route=main_route,
            task_port_ref=task_port_ref,
            tool_snapshot=tool_snapshot,
            descriptor_refs=task_port_tools[task_port_ref],
        )
        for task_port_ref in task_port_refs
    }
    route_registry = ManagementRouteRegistry(
        task_port_routes,
        routes_by_model_ref={ref: route for ref, route in routes_by_model_ref.items() if ref not in reviewer_refs},
    )
    policy_registry = ManagementContextPolicyRegistry(
        {
            task_port_ref: _context_policy(
                settings_revision=settings.revision,
                admission_task_settings_sha256=(
                    initial_task_settings.snapshot_sha256
                ),
                system_instructions=preferences.base_prompt,
                task_port_ref=task_port_ref,
                capability=task_port_routes[task_port_ref].capability,
            )
            for task_port_ref in task_port_refs
        }
    )
    from .task_runtime_kernel import CurrentTaskProductionConfiguration

    composition = CurrentTaskProductionConfiguration(
        data_root=kernel_data_root,
        runtime_instance_ref=roots.runtime_instance_ref,
        settings_store=settings_store,
        route_registry=route_registry,
        policy_registry=policy_registry,
        tool_registry=tool_registry,
        projector_registry=projector_registry,
        budget_policy=budget_policy,
        name_catalog=name_catalog,
        title_resolver=title_resolver,
        origin_authenticator=_RegisteredOriginAuthenticator(
            tuple(grant.origin for grant in task_grants.values()),
            host_authenticator=trusted_host_origin_authenticator,
        ),
        child_coordination=child_coordination,
        shared_channel_config_root=roots.channel_config_root,
        shared_search_config=roots.search_channel_config,
        shared_channel_cache=cache,
    )

    supplied_standard_authority = (
        standard_port_authority,
        task_evidence_by_name,
        control_evidence_by_name,
    )
    if all(item is None for item in supplied_standard_authority):
        standard_authority = StandardPortAuthorityRegistry()
        task_evidence = {
            name: standard_authority.register_task(grant)
            for name, grant in task_grants.items()
        }
        control_evidence = {
            name: standard_authority.register_control(grant)
            for name, grant in control_grants.items()
        }
        standard_authority.seal()
    elif any(item is None for item in supplied_standard_authority):
        raise ProductionConfigError(
            "standard-port authority reuse requires one complete registration"
        )
    else:
        assert standard_port_authority is not None
        assert task_evidence_by_name is not None
        assert control_evidence_by_name is not None
        standard_authority = standard_port_authority
        task_evidence = dict(task_evidence_by_name)
        control_evidence = dict(control_evidence_by_name)
        if (
            type(standard_authority) is not StandardPortAuthorityRegistry
            or set(task_evidence) != set(task_grants)
            or set(control_evidence) != set(control_grants)
            or any(
                not standard_authority.task_registration_is_exact(
                    task_evidence[name], grant
                )
                for name, grant in task_grants.items()
            )
            or any(
                not standard_authority.control_registration_is_exact(
                    control_evidence[name], grant
                )
                for name, grant in control_grants.items()
            )
        ):
            raise ProductionConfigError(
                "reused standard-port authority differs from its caller grants"
            )
    web_plan = KernelWebRuntimePlan(
        descriptor_checked_at_unix_ms=checked_at,
        registry_sealed_at_unix_ms=tool_snapshot.sealed_at_unix_ms,
        management_revision=web_management_snapshot.revision,
        management_snapshot_sha256=(
            web_management_snapshot.snapshot_sha256
        ),
        search_backend=web_management_snapshot.backend,
        default_limit=web_management_snapshot.default_limit,
        default_region=web_management_snapshot.default_region,
        default_safesearch=web_management_snapshot.default_safesearch,
        default_time_range=web_management_snapshot.default_time_range,
        request_timeout_seconds=(
            web_management_snapshot.request_timeout_seconds
        ),
        credential_ref=web_management_snapshot.credential_ref,
        credential_present=web_management_snapshot.credential_present,
        credential_generation=(
            web_management_snapshot.credential_generation
        ),
        availability=(
            ToolAvailabilityState.AVAILABLE
            if web_management_snapshot.availability
            is WebManagementAvailability.AVAILABLE
            else ToolAvailabilityState.DORMANT
        ),
        unavailable_reason=(
            None
            if web_management_snapshot.availability
            is WebManagementAvailability.AVAILABLE
            else "llm.workbench.v2.web.required_credential_missing"
        ),
    )
    return WorkbenchV2ProductionAssembly(
        composition=composition,
        effect_queue=None,
        provider_runtime_plan=provider_plan,
        provider_routes=sealed_provider_routes,
        provider_runtime_host=provider_host,
        ocr_runtime_owner=ocr_owner,
        control_plane_plan=KernelControlPlanePlan(
            config_dir=control_root,
            model_options=model_catalog,
            name_catalog=name_catalog,
            consultation_policies=_beichen_consultation_policies(task_grants),
        ),
        managed_catalog_snapshot=managed_catalog_snapshot,
        provider_catalog_snapshot=provider_catalog_snapshot,
        standard_port_authority=standard_authority,
        web_management_snapshot=web_management_snapshot,
        web_runtime_plan=web_plan,
        tool_backends=tool_bundle.backends,
        tool_backend_identity_authorities=(
            tool_bundle.backend_identity_authorities
        ),
        task_evidence_by_name=MappingProxyType(task_evidence),
        control_evidence_by_name=MappingProxyType(control_evidence),
    )


__all__ = [
    "DEFAULT_NON_WEB_TOOL_PROJECTOR_REF",
    "DEFAULT_NON_WEB_TOOL_PROJECTOR_REVISION",
    "ManagedNonWebToolBundle",
    "ProductionConfigError",
    "WorkbenchV2ProductionAssembly",
    "assemble_workbench_v2_production_config",
    "validate_workbench_v2_production_settings",
]
