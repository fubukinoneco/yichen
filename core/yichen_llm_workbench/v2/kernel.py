from __future__ import annotations

import os
import re
import threading
import weakref
from collections.abc import Mapping
from contextlib import contextmanager
from pathlib import Path
from types import MappingProxyType
from typing import Literal

from pydantic import Field, model_validator

from ..contracts import (
    ChannelsConfig,
    RuntimeConfig,
    WebSearchBackend,
    WebSearchSafeSearch,
    WebSearchSettingsConfig,
    WebSearchTimeRange,
)
from ..runtime import (
    WorkbenchRuntime,
    _v2_owned_runtime_is_unclaimed,
    _v2_owned_runtime_owner_is_exact,
    _v2_owned_runtime_provider_factory_is_exact,
)
from ..search import WebSearchService
from ..web_open import (
    ManagedRobotsPolicy,
    ManagedProcessWebSupervisor,
    StdlibPinnedWebTransport,
    WebOpenService,
)
from ..web_policy import ManagedSystemDnsResolver
from ..web_readers import ManagedBuiltinWebReader
from .admission import (
    B04StartupRecoveryCoordinator,
    B04StartupRecoveryResult,
)
from .artifacts import ArtifactIngressService
from .budget import (
    B06ConflictError,
    BudgetPolicySnapshot,
    ToolAttemptReservationProfile,
    validate_child_enabled_budget_policy,
)
from .composition import WorkbenchV2ProductionComposition, _production_component_ready
from .consultation import (
    CONSULTATION_DELIVERY_AUTHORITY_REF,
    CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ConsultationDeadlineDecision,
    ConsultationDeliveryIntentVerifier,
)
from .children import (
    ChildRuntimeLaunchAbortReason,
    ChildRuntimeLaunchAbortReceipt,
    ChildRuntimeLaunchNotExecutedError,
    ChildRuntimeLaunchRequest,
    ChildSpawnAuthorization,
    ChildSpawnRequest,
)
from .config import ChildModelSelectionPolicy, WorkbenchV2Settings
from .contracts import (
    AgentExecutionOwner,
    CleanupContinuationState,
    ParentReviewDisposition,
    PlanItemState,
    WorkbenchV2Contract,
    TaskLifecycleState,
    canonical_json_bytes,
    canonical_sha256,
)
from .control_settings import ControlSettingsService, WorkbenchV2SettingsStore
from .credential_store import (
    CREDENTIAL_REF_PATTERN,
    CredentialNotConfigured,
    CredentialStore,
    native_search_credential_ref,
)
from .effect_queue import DurableEffectClaimQueue
from .finalization import FinalizationController
from .finalization_barriers import ToolFinalizationObligationPort
from .lifecycle import EffectLeaseFence, EffectStartAuthorityRegistration
from .leases import _main_session_checkpoint
from .main_agent import (
    CanonicalProviderProposalProjector,
    _issue_canonical_provider_proposal_projector,
    _preflight_canonical_provider_projector_terminal_retirement,
    _retire_canonical_provider_projector_for_kernel,
    _revoke_canonical_provider_projectors_for_kernel,
)
from .model_options import ModelOptionCatalog
from .name_catalog import NameCatalog
from .planning import (
    PlanCommittedEventData,
    ProgressCommittedEventData,
    is_autonomous_loop_plan,
    latest_plan_revision,
)
from .provider_runtime import (
    B05ProviderDispatchAuthority,
    ProviderRuntimeBinding,
    ProviderRuntimePolicy,
    ProviderRuntimeRouteRegistration,
    _issue_production_provider_runtime_binding,
    _provider_runtime_binding_is_production,
    _preflight_production_provider_runtime_retirement,
    _retire_production_provider_runtime_for_kernel,
    _revoke_production_provider_runtime_activation,
)
from .provider_runtime_host import (
    ProviderRuntimeHost,
    ProviderRuntimeHostError,
    _ProviderRuntimeHostCleanStartAbort,
    _ProviderRuntimeHostPoisonedStartAbort,
    _prepare_provider_runtime_host,
    _provider_runtime_host_is_issued,
)
from .steps import (
    B05_PROVIDER_EFFECT_AUTHORITY_REF,
    B05_TOOL_EFFECT_AUTHORITY_REF,
    StepClosedEventData,
    open_prepared_steps,
)
from .standard_control_port import dispatch_standard_control_request
from .standard_port_authority import (
    StandardControlPortEvidence,
    StandardPortAuthorityConfigurationError,
    StandardPortAuthorityRegistry,
    StandardTaskPortEvidence,
)
from .standard_port_contracts import (
    StandardControlResponse,
    StandardTaskCallerGrant,
    StandardTaskResponse,
)
from .standard_task_port import (
    _StandardTaskResolutionHints,
    dispatch_standard_task_request,
)
from .timing_diagnostics import timing_span
from .out_of_band_diagnostics import (
    attach_recovery_envelope_diagnostic,
    recovery_envelope_diagnostic,
)
from .store.final_records import FinalLedgerCandidate, FinalLedgerStore
from .store.events import LedgerEvent
from .store.identity_allocator import IdentityAllocator
from .store.store import (
    IdempotencyConflictError,
    LedgerConflictError,
    _LiveRuntimeEpochCloseError,
    _LiveRuntimeEpochCloseOutcome,
    TaskExecutionStore,
    _LiveRuntimeEpochRequest,
    _WriterFileLock,
)
from .lifecycle import _CrossProcessFileLock
from .tools.execution_gateway import (
    B03DurableToolAttemptLedger,
    B03TaskRoutedToolVerifierPorts,
    B04ToolEffectStartVerifier,
    B06ToolBudgetAuthority,
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
    ToolExecutionBackend,
    UnifiedToolExecutionGateway,
)
from .tools.execution_context import TaskToolExecutionContextFactory
from .tools.descriptors import ToolAvailabilityState, UnifiedToolDescriptor
from .tools.registry import (
    _AcceptedTaskToolCatalog,
    _AcceptedTaskToolCatalogCell,
    StepToolDisclosure,
    TaskToolEnvelope,
    ToolEnvelopeViolation,
    task_tool_catalog_cache_key,
)
from .tools.web import (
    WEB_ATTEMPT_SNAPSHOT_EVENT,
    WEB_ATTEMPT_WRITER_AUTHORITY_EVENT,
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    WebRuntimeComposition,
    _B12WebFinalizationAuthority,
    _create_web_runtime_production_root,
    _create_managed_web_runtime_composition_for_kernel,
    _preflight_web_runtime_production_root_retirement_for_kernel,
    _retire_web_runtime_production_root_for_kernel,
    _revoke_web_runtime_production_roots_for_kernel,
    create_web_result_projector,
    create_web_tool_descriptors,
)
from .task_driver import _TaskRuntimeDriver

from .delegation import ChildSagaConflictError, ChildSpawnIntent, SPAWN_INTENT_EVENT


class KernelError(RuntimeError):
    code = "llm.workbench.v2.kernel_error"


def _managed_backend_identity_is_exact(
    *,
    descriptor: object,
    backend: object,
    authority: object,
) -> bool:
    verifier = getattr(authority, "verify_backend_identity", None)
    if not callable(verifier):
        return False
    try:
        return verifier(descriptor=descriptor, backend=backend) is True
    except Exception:
        return False


class KernelConflictError(KernelError):
    code = "llm.workbench.v2.kernel_conflict"


class KernelDormantError(KernelError):
    code = "llm.workbench.v2.kernel_dormant"


class _KernelConstructorRootPoisoned(KernelConflictError):
    """Signals that a pre-publication physical owner cannot be released."""


_KERNEL_PHASE_CONSTRUCTED = "constructed"
_KERNEL_PHASE_ACTIVATING = "activating"
_KERNEL_PHASE_ACTIVE = "active"
_KERNEL_PHASE_STOPPING = "stopping"
_KERNEL_PHASE_STOPPED = "stopped"
_KERNEL_PHASE_RETIRING = "retiring"
_KERNEL_PHASE_RETIRED = "retired"
_KERNEL_PHASE_FAILED = "failed"
_TOOL_GATEWAY_CATALOG_ISSUER = object()


class _IssuedTaskToolGatewayCatalog:
    """One immutable catalog binding accepted before a gateway is published."""

    __slots__ = (
        "_authority_map",
        "_backend_map",
        "_descriptor_refs",
        "_execution_id",
        "_gateway",
        "_issuer",
        "_owner_lock",
    )

    def __init__(
        self,
        *,
        owner_lock: object,
        execution_id: str,
        descriptor_refs: tuple[str, ...],
        gateway: UnifiedToolExecutionGateway,
        _issuer: object,
    ) -> None:
        if _issuer is not _TOOL_GATEWAY_CATALOG_ISSUER:
            raise KernelConflictError("Task tool catalog issuer is not trusted")
        self._owner_lock = owner_lock
        self._execution_id = execution_id
        self._descriptor_refs = descriptor_refs
        self._gateway = gateway
        self._backend_map = gateway._backends
        self._authority_map = gateway._backend_identity_authorities
        self._issuer = _issuer

    def is_active_for(
        self,
        *,
        owner_lock: object,
        execution_id: str,
        descriptor_refs: tuple[str, ...],
        gateway: UnifiedToolExecutionGateway,
    ) -> bool:
        return bool(
            self._issuer is _TOOL_GATEWAY_CATALOG_ISSUER
            and self._owner_lock is owner_lock
            and self._execution_id == execution_id
            and self._descriptor_refs is descriptor_refs
            and self._gateway is gateway
            and gateway._backends is self._backend_map
            and gateway._backend_identity_authorities is self._authority_map
        )


class _KernelChildPhysicalStartRejected(KernelConflictError):
    """Typed no-effect rejection observed under the canonical launch fence."""

    def __init__(
        self,
        *,
        reason: ChildRuntimeLaunchAbortReason,
        observed_at_unix_ms: int,
        observed_head_sequence: int,
        observed_head_transaction_sha256: str,
        spawn_request_sha256: str,
        spawn_intent_sha256: str,
        authorization_sha256: str,
    ) -> None:
        super().__init__(f"Child physical start rejected: {reason.value}")
        self.reason = reason
        self.observed_at_unix_ms = observed_at_unix_ms
        self.observed_head_sequence = observed_head_sequence
        self.observed_head_transaction_sha256 = (
            observed_head_transaction_sha256
        )
        self.spawn_request_sha256 = spawn_request_sha256
        self.spawn_intent_sha256 = spawn_intent_sha256
        self.authorization_sha256 = authorization_sha256


class KernelProviderRuntimePlan(WorkbenchV2Contract):
    """Data-only production runtime input; executable factories are kernel-owned."""

    schema_version: Literal["1.0"] = "1.0"
    runtime_config: RuntimeConfig
    channels_config: ChannelsConfig
    resource_root: str | None = Field(default=None, min_length=1, max_length=2048)
    model_asset_root: str | None = Field(
        default=None,
        min_length=1,
        max_length=2048,
    )

    @model_validator(mode="after")
    def validate_managed_roots(self) -> "KernelProviderRuntimePlan":
        if self.model_asset_root is not None and self.resource_root is None:
            raise ValueError("model_asset_root requires resource_root")
        return self


class KernelWebRuntimePlan(WorkbenchV2Contract):
    """Data-only recipes for kernel-built web services; it carries no callable."""

    schema_version: Literal["1.0"] = "1.0"
    search_recipe_ref: Literal["workbench.web-search.managed.v1"] = (
        "workbench.web-search.managed.v1"
    )
    open_recipe_ref: Literal["workbench.web-open.managed-process.v1"] = (
        "workbench.web-open.managed-process.v1"
    )
    descriptor_checked_at_unix_ms: int = Field(default=0, ge=0)
    registry_sealed_at_unix_ms: int = Field(default=0, ge=0)
    management_revision: int = Field(default=0, ge=0)
    management_snapshot_sha256: str = Field(
        default="0" * 64,
        pattern=r"^[0-9a-f]{64}$",
    )
    search_backend: WebSearchBackend = WebSearchBackend.LOCAL_NO_API
    default_limit: int = Field(default=8, ge=1, le=20)
    default_region: str = Field(default="cn-zh", min_length=2, max_length=17)
    default_safesearch: WebSearchSafeSearch = WebSearchSafeSearch.MODERATE
    default_time_range: WebSearchTimeRange | None = None
    request_timeout_seconds: float = Field(default=15.0, ge=2.0, le=60.0)
    credential_ref: str | None = Field(
        default=None,
        pattern=CREDENTIAL_REF_PATTERN,
    )
    credential_present: bool = False
    credential_generation: int = Field(default=0, ge=0)
    availability: ToolAvailabilityState = ToolAvailabilityState.AVAILABLE
    unavailable_reason: str | None = Field(default=None, max_length=192)

    @model_validator(mode="after")
    def validate_management_binding(self) -> "KernelWebRuntimePlan":
        if self.availability not in {
            ToolAvailabilityState.AVAILABLE,
            ToolAvailabilityState.DORMANT,
        }:
            raise ValueError("managed web availability is invalid")
        if self.search_backend is WebSearchBackend.LOCAL_NO_API:
            if (
                self.credential_ref is not None
                or self.credential_present
                or self.credential_generation != 0
                or self.availability is not ToolAvailabilityState.AVAILABLE
                or self.unavailable_reason is not None
            ):
                raise ValueError(
                    "local web search cannot carry credential or dormant state"
                )
            return self

        if self.credential_ref != native_search_credential_ref(
            self.search_backend.value
        ):
            raise ValueError("managed web credential reference is not canonical")
        if self.credential_present:
            if (
                self.credential_generation < 1
                or self.availability is not ToolAvailabilityState.AVAILABLE
                or self.unavailable_reason is not None
            ):
                raise ValueError("managed web credential binding is invalid")
        elif (
            self.availability is not ToolAvailabilityState.DORMANT
            or self.unavailable_reason
            != "llm.workbench.v2.web.required_credential_missing"
        ):
            raise ValueError("missing managed web credential must be dormant")
        return self


_KERNEL_WEB_RUNTIME_PLAN_EVENT = "b12.web_runtime.managed_plan.v1"


class _KernelWebRuntimePlanFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    plan: KernelWebRuntimePlan
    management_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    descriptor_sha256_by_ref: tuple[tuple[str, str], ...]
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    fact_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_fact(self) -> "_KernelWebRuntimePlanFact":
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if (
            self.plan_sha256 != canonical_sha256(self.plan)
            or self.descriptor_sha256_by_ref
            != tuple(sorted(self.descriptor_sha256_by_ref))
            or tuple(item[0] for item in self.descriptor_sha256_by_ref)
            != (WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF)
            or any(
                re.fullmatch(r"[0-9a-f]{64}", item[1]) is None
                for item in self.descriptor_sha256_by_ref
            )
            or self.fact_sha256 != canonical_sha256(unsigned)
        ):
            raise ValueError("kernel web runtime plan fact digest conflicts")
        return self

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        plan: KernelWebRuntimePlan,
        management_registry_sha256: str,
        descriptor_sha256_by_ref: tuple[tuple[str, str], ...],
    ) -> "_KernelWebRuntimePlanFact":
        values = {
            "schema_version": "1.0",
            "execution_id": execution_id,
            "plan": plan,
            "management_registry_sha256": management_registry_sha256,
            "descriptor_sha256_by_ref": descriptor_sha256_by_ref,
            "plan_sha256": canonical_sha256(plan),
        }
        unsigned = {
            **values,
            "plan": plan.model_dump(mode="json"),
            "descriptor_sha256_by_ref": [
                list(item) for item in descriptor_sha256_by_ref
            ],
        }
        return cls(
            **values,
            fact_sha256=canonical_sha256(unsigned),
        )


class KernelControlPlanePlan:
    """Non-secret construction inputs for the kernel-owned config authorities."""

    __slots__ = (
        "config_dir",
        "consultation_policies",
        "model_options",
        "name_catalog",
        "_sealed",
    )

    def __init__(
        self,
        *,
        config_dir: Path | str,
        model_options: ModelOptionCatalog,
        name_catalog: NameCatalog,
        consultation_policies: Mapping[str, ConsultationDeadlineDecision],
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        if (
            type(model_options) is not ModelOptionCatalog
            or type(name_catalog) is not NameCatalog
            or type(consultation_policies) is not dict
            or any(
                not isinstance(task_port_ref, str)
                or not task_port_ref
                or len(task_port_ref) > 192
                or type(policy) is not ConsultationDeadlineDecision
                for task_port_ref, policy in consultation_policies.items()
            )
        ):
            raise KernelConflictError("kernel control-plane plan is invalid")
        self.config_dir = _canonical_root(config_dir)
        self.model_options = model_options
        self.name_catalog = name_catalog
        self.consultation_policies = MappingProxyType(
            dict(consultation_policies)
        )
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("kernel control-plane plan is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("kernel control-plane plan cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("kernel control-plane plan cannot be copied")


class KernelWebRuntimeHandle(WorkbenchV2Contract):
    """Opaque projection of a composed web runtime; it carries no authority."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    handle_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @classmethod
    def create(cls, execution_id: str) -> "KernelWebRuntimeHandle":
        return cls(
            execution_id=execution_id,
            handle_sha256=canonical_sha256(
                {"execution_id": execution_id, "kind": "web_runtime"}
            ),
        )


class KernelToolClosureSummary(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    executed: tuple[bool, ...]
    b09_head_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    b12_head_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class WorkbenchV2TaskPort:
    """Opaque Task-only facade bound to one registered caller capability."""

    __slots__ = ("__weakref__",)

    def __copy__(self):
        raise TypeError("standard Task port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("standard Task port cannot be copied")

    def __reduce__(self):
        raise TypeError("standard Task port cannot be serialized")

    def __reduce_ex__(self, protocol):
        del protocol
        raise TypeError("standard Task port cannot be serialized")

    def call(self, payload: Mapping[str, object]) -> StandardTaskResponse:
        return _invoke_standard_task_port(self, payload=payload)


class WorkbenchV2ControlPort:
    """Opaque Control-only facade bound to one registered caller capability."""

    __slots__ = ("__weakref__",)

    def __copy__(self):
        raise TypeError("standard Control port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("standard Control port cannot be copied")

    def __reduce__(self):
        raise TypeError("standard Control port cannot be serialized")

    def __reduce_ex__(self, protocol):
        del protocol
        raise TypeError("standard Control port cannot be serialized")

    def call(self, payload: Mapping[str, object]) -> StandardControlResponse:
        return _invoke_standard_control_port(self, payload=payload)


class WorkbenchV2ApplicationPort:
    """Internal kernel facade; external adapters receive only a narrow port."""

    __slots__ = ("__weakref__",)

    def __copy__(self):
        raise TypeError("production application port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("production application port cannot be copied")

    def __reduce__(self):
        raise TypeError("production application port cannot be serialized")

    def stop(self) -> None:
        _invoke_kernel_application_port(self, "stop")

    @property
    def lifecycle_phase(
        self,
    ) -> Literal["active", "stopping", "stopped", "failed"]:
        return _invoke_kernel_application_port(self, "lifecycle_phase")

    def retire(self) -> None:
        _invoke_kernel_application_port(self, "retire")

    def startup(self, **kwargs):
        return _invoke_kernel_application_port(self, "startup", **kwargs)

    def issue_task_port(
        self,
        *,
        evidence: StandardTaskPortEvidence,
    ) -> WorkbenchV2TaskPort:
        return _invoke_kernel_application_port(
            self,
            "issue_standard_task_port",
            evidence=evidence,
        )

    def issue_control_port(
        self,
        *,
        evidence: StandardControlPortEvidence,
    ) -> WorkbenchV2ControlPort:
        return _invoke_kernel_application_port(
            self,
            "issue_standard_control_port",
            evidence=evidence,
        )

    def dispatch_trusted_host_task(
        self,
        *,
        caller: StandardTaskCallerGrant,
        payload: Mapping[str, object],
        tool_attachment=None,
        plugin_plan=None,
        beichen_skill_access=None,
    ) -> StandardTaskResponse:
        """Dispatch a caller scope authenticated by the owning host adapter."""

        return _invoke_kernel_application_port(
            self,
            "dispatch_trusted_host_task",
            caller=caller,
            payload=payload,
            **({"tool_attachment": tool_attachment} if tool_attachment is not None else {}),
            **({"plugin_plan": plugin_plan} if plugin_plan is not None else {}),
            **({"beichen_skill_access": beichen_skill_access} if beichen_skill_access is not None else {}),
        )

    def trusted_task_binding(self, execution_id: str) -> tuple[object, str, str | None]:
        """Return the minimum host-routing identity for one internal execution."""

        return _invoke_kernel_application_port(
            self,
            "trusted_task_binding",
            execution_id=execution_id,
        )

    def read_trusted_component_delivered_image(self, *, caller, request):
        """Private local host copy-out; does not add a public Task operation."""
        return _invoke_kernel_application_port(self,
            "read_trusted_component_delivered_image", caller=caller, request=request)

    def dispatch_trusted_local_task_projection(self, *, operation, scope, payload):
        """Finite personal-source management, never a reconstructed Task grant."""
        return _invoke_kernel_application_port(self, "dispatch_trusted_local_task_projection",
            operation_name=operation, scope=scope, payload=payload)

    def record_task_release_probe(
        self,
        execution_id: str,
        *,
        resource: str,
        phase: str,
        outcome: str,
    ) -> None:
        _invoke_kernel_application_port(
            self,
            "record_task_release_probe",
            execution_id=execution_id,
            resource=resource,
            phase=phase,
            outcome=outcome,
        )

    @property
    def system_release_ready(self) -> bool:
        return bool(_invoke_kernel_application_port(self, "release_ready"))

    def reconfiguration_live_task_count(self) -> int:
        return _invoke_kernel_application_port(self, "reconfiguration_live_task_count")

    def publish_provider_catalog(self, **kwargs) -> None:
        _invoke_kernel_application_port(self, "publish_provider_catalog", **kwargs)

    def bind_provider_catalog_identity(self, identity) -> None:
        _invoke_kernel_application_port(self, "bind_provider_catalog_identity", identity=identity)

    def install_interactive_authority(self, validate_binding, *, sequence_transport=None, browser_transport=None) -> None:
        _invoke_kernel_application_port(self, "install_interactive_authority",
                                        validate_binding=validate_binding, sequence_transport=sequence_transport,
                                        browser_transport=browser_transport)

    def dispatch_interactive(self, *, binding, operation, request):
        return _invoke_kernel_application_port(self, "dispatch_interactive", binding=binding,
                                               operation_name=operation, request=request)

    def review_interactive_action(self, **kwargs):
        return _invoke_kernel_application_port(self, "review_interactive_action", **kwargs)

    def _admit_interactive_voice(self, *, operation, **kwargs):
        return _invoke_kernel_application_port(self, "admit_interactive_voice", voice_operation=operation, **kwargs)

    def execute_interactive_voice(self, *, admission):
        return _invoke_kernel_application_port(self, "execute_interactive_voice", admission=admission)

    def reconcile(self, **kwargs):
        return _invoke_kernel_application_port(
            self,
            "provider_reconcile",
            **kwargs,
        )

    def dispatch_claimed(self, **kwargs):
        return _invoke_kernel_application_port(
            self,
            "provider_dispatch",
            **kwargs,
        )

    def execute_ocr_chat_inline(self, **kwargs) -> str:
        return _invoke_kernel_application_port(
            self,
            "ocr_chat_inline",
            **kwargs,
        )

    def execute_ocr_chat_forward(self, **kwargs):
        return _invoke_kernel_application_port(self, "ocr_chat_forward", **kwargs)

    def complete_ocr_chat_inline(self, *, task_id: str) -> None:
        _invoke_kernel_application_port(
            self,
            "ocr_chat_complete",
            task_id=task_id,
        )

    def compose_web_runtime(self, *, execution_id: str) -> KernelWebRuntimeHandle:
        return _invoke_kernel_application_port(
            self,
            "compose_web",
            execution_id=execution_id,
        )

    def compose_tool_runtime(
        self,
        *,
        execution_id: str,
        envelope: TaskToolEnvelope,
    ) -> None:
        _invoke_kernel_application_port(
            self,
            "compose_tools",
            execution_id=execution_id,
            envelope=envelope,
        )

    def execute_web_tool(self, *, execution_id: str, **gateway_call):
        return _invoke_kernel_application_port(
            self,
            "execute_web",
            execution_id=execution_id,
            gateway_call=gateway_call,
        )

    def finalize_execution(self, execution_id: str):
        return _invoke_kernel_application_port(
            self,
            "finalize",
            execution_id=execution_id,
        )

    def inspect_tool_closure(self, execution_id: str) -> KernelToolClosureSummary:
        return _invoke_kernel_application_port(
            self,
            "inspect_tool_closure",
            execution_id=execution_id,
        )

class _CompositionKernelBinding:
    __slots__ = ("__weakref__",)


class CanonicalChildAllocationProof(WorkbenchV2Contract):
    """Kernel-issued proof that one B08 request consumes one approved B05 allocation."""

    schema_version: Literal["1.0"] = "1.0"
    task_execution_id: str = Field(min_length=1, max_length=192)
    assignment_id: str = Field(min_length=1, max_length=192)
    candidate_ref: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    main_owner: AgentExecutionOwner
    spawn_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    allocation_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    spawn_intent_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    progress_event_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    continuation_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    approved_plan_revision_id: str = Field(min_length=1, max_length=192)
    approved_plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    main_session_id: str = Field(min_length=1, max_length=192)
    main_lease_id: str = Field(min_length=1, max_length=192)
    lease_owner_ref: str = Field(min_length=1, max_length=192)
    issued_at_unix_ms: int = Field(ge=0)
    lease_deadline_unix_ms: int = Field(ge=0)
    issued_head_sequence: int = Field(ge=1)
    issued_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    proof_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_proof(self) -> "CanonicalChildAllocationProof":
        if (
            self.main_owner.task_execution_id != self.task_execution_id
            or self.issued_at_unix_ms >= self.lease_deadline_unix_ms
            or canonical_sha256(
                self.model_dump(mode="json", exclude={"proof_sha256"})
            )
            != self.proof_sha256
        ):
            raise ValueError("canonical Child allocation proof digest conflicts")
        return self


class KernelManagedChildPolicy(WorkbenchV2Contract):
    """One Task's frozen Child authority plus live next-acquisition capacity."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    task_port_ref: str = Field(min_length=1, max_length=192)
    admission_task_settings_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    admission_settings_revision: int = Field(ge=1)
    allowed_model_refs: tuple[str, ...] = Field(default=(), max_length=512)
    child_model_selection_policy: ChildModelSelectionPolicy
    parent_capabilities: tuple[str, ...] = Field(default=(), max_length=512)
    child_slots_per_main: int = Field(ge=0)
    delegation_enabled: bool
    acquisition_settings_revision: int = Field(ge=1)
    policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_policy(self) -> "KernelManagedChildPolicy":
        if (
            self.delegation_enabled
            != (self.child_slots_per_main > 0 and bool(self.allowed_model_refs))
            or len(set(self.allowed_model_refs)) != len(self.allowed_model_refs)
            or tuple(sorted(set(self.parent_capabilities)))
            != self.parent_capabilities
            or canonical_sha256(
                self.model_dump(mode="json", exclude={"policy_sha256"})
            )
            != self.policy_sha256
        ):
            raise ValueError("kernel Child policy does not match managed settings")
        return self


def _canonical_root(path: Path | str) -> Path:
    return Path(os.path.realpath(Path(path).expanduser().absolute()))


class _KernelTerminalRetirementCapability:
    """One-thread snapshot of every broker claim removed by terminal retire."""

    __slots__ = (
        "application_ports",
        "completed_execution_ids",
        "composition_binding",
        "composition_record",
        "config_key",
        "control_port_bindings",
        "data_key",
        "kernel_ref",
        "task_port_bindings",
        "thread_id",
    )

    def __init__(
        self,
        *,
        kernel: object,
        completed_execution_ids: tuple[str, ...],
        data_key: str,
        config_key: str,
        application_ports: tuple[object, ...],
        task_port_bindings: tuple[tuple[object, object], ...],
        control_port_bindings: tuple[tuple[object, object], ...],
        composition_binding: object,
        composition_record: object,
    ) -> None:
        self.kernel_ref = weakref.ref(kernel)
        self.thread_id = threading.get_ident()
        self.completed_execution_ids = completed_execution_ids
        self.data_key = data_key
        self.config_key = config_key
        self.application_ports = application_ports
        self.task_port_bindings = task_port_bindings
        self.control_port_bindings = control_port_bindings
        self.composition_binding = composition_binding
        self.composition_record = composition_record


def _build_kernel_issuer_broker():
    lock = threading.RLock()
    pending: dict[int, object] = {}
    issued: weakref.WeakSet[object] = weakref.WeakSet()
    roots_by_data: dict[str, object] = {}
    roots_by_config: dict[str, object] = {}
    application_roots: weakref.WeakKeyDictionary[object, object] = (
        weakref.WeakKeyDictionary()
    )
    task_port_roots: weakref.WeakKeyDictionary[
        object,
        tuple[object, StandardTaskPortEvidence],
    ] = weakref.WeakKeyDictionary()
    control_port_roots: weakref.WeakKeyDictionary[
        object,
        tuple[object, StandardControlPortEvidence],
    ] = weakref.WeakKeyDictionary()
    composition_bindings: weakref.WeakKeyDictionary[object, dict[str, object]] = (
        weakref.WeakKeyDictionary()
    )

    def occupied(entry: object | None) -> bool:
        if isinstance(entry, weakref.ReferenceType):
            return entry() is not None
        return entry is not None

    def release_reservation(
        *,
        ticket: object,
        data_key: str,
        config_key: str,
    ) -> None:
        pending.pop(id(ticket), None)
        if roots_by_data.get(data_key) is ticket:
            roots_by_data.pop(data_key, None)
        if roots_by_config.get(config_key) is ticket:
            roots_by_config.pop(config_key, None)

    def consume(ticket: object) -> bool:
        with lock:
            return pending.pop(id(ticket), None) is ticket

    def is_issued(value: object) -> bool:
        with lock:
            return value in issued

    def issue_composition_binding(
        kernel: object,
        composition: object,
    ) -> _CompositionKernelBinding:
        with lock:
            if (
                kernel not in issued
                or getattr(kernel, "_phase", None) != _KERNEL_PHASE_ACTIVATING
                or getattr(kernel, "composition", None) is not composition
            ):
                raise KernelConflictError(
                    "production composition binding issuer is not active"
                )
            token = _CompositionKernelBinding()
            composition_bindings[token] = {
                "kernel": weakref.ref(kernel),
                "composition": weakref.ref(composition),
                "tool_ports": None,
            }
            return token

    def composition_is_exact(
        token: object,
        composition: object,
        kernel: object | None = None,
    ) -> bool:
        with lock:
            record = composition_bindings.get(token)
            if record is None:
                return False
            kernel_ref = record["kernel"]
            composition_ref = record["composition"]
            bound_kernel = (
                kernel_ref()
                if isinstance(kernel_ref, weakref.ReferenceType)
                else None
            )
            return bool(
                isinstance(composition_ref, weakref.ReferenceType)
                and composition_ref() is composition
                and bound_kernel in issued
                and (kernel is None or bound_kernel is kernel)
            )

    def bind_composition_tool_ports(
        token: object,
        composition: object,
        kernel: object,
        ports: object,
    ) -> bool:
        with lock:
            record = composition_bindings.get(token)
            if (
                record is None
                or not composition_is_exact(token, composition, kernel)
                or record["tool_ports"] is not None
            ):
                return False
            record["tool_ports"] = ports
            return True

    def composition_tool_ports_are_exact(
        token: object,
        composition: object,
        ports: object,
    ) -> bool:
        with lock:
            record = composition_bindings.get(token)
            return bool(
                record is not None
                and composition_is_exact(token, composition)
                and record["tool_ports"] is ports
            )

    def publish_application_port(kernel: object) -> WorkbenchV2ApplicationPort:
        with lock:
            if kernel not in issued:
                raise KernelConflictError("production kernel was not issued")
            port = WorkbenchV2ApplicationPort()
            application_roots[port] = kernel
            return port

    def invoke_application_port(
        port: object,
        operation: str,
        **kwargs,
    ):
        with lock:
            kernel = application_roots.get(port)
        if (
            type(port) is not WorkbenchV2ApplicationPort
            or kernel is None
            or kernel not in issued
        ):
            raise KernelDormantError("production application port is dormant")
        if operation == "stop":
            kernel.stop_provider_runtime()
            return None
        if operation == "lifecycle_phase":
            with kernel._application_condition:
                phase = kernel._phase
            if phase not in {
                _KERNEL_PHASE_ACTIVE,
                _KERNEL_PHASE_STOPPING,
                _KERNEL_PHASE_STOPPED,
                _KERNEL_PHASE_FAILED,
            }:
                raise KernelDormantError(
                    "production application lifecycle phase is unavailable"
                )
            return phase
        if operation == "retire":
            kernel.retire()
            return None
        with kernel._application_operation_scope():
            binding = getattr(kernel, "_provider_binding", None)
            if operation == "startup":
                return kernel.startup(**kwargs)
            if operation == "release_ready":
                return kernel.system_release_ready
            if operation in {"publish_provider_catalog", "bind_provider_catalog_identity"}:
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("provider publication requires the current task kernel")
                if operation == "publish_provider_catalog":
                    return kernel.publish_provider_catalog(**kwargs)
                if kernel._provider_catalog_identity is not None:
                    raise KernelConflictError("provider catalog identity is already bound")
                kernel._provider_catalog_identity = kwargs["identity"]
                return None
            if operation == "ocr_chat_forward":
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("OCR forwarding requires the current task kernel")
                return kernel.execute_ocr_chat_forward(**kwargs)
            if operation in {"install_interactive_authority", "dispatch_interactive"}:
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("interactive calls require the current shared kernel")
                if operation == "install_interactive_authority":
                    return kernel.install_interactive_authority(
                        kwargs["validate_binding"], sequence_transport=kwargs.get("sequence_transport"),
                        browser_transport=kwargs.get("browser_transport"),
                    )
                return kernel.dispatch_interactive(kwargs["binding"], kwargs["operation_name"], kwargs["request"])
            if operation == "review_interactive_action":
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("approval reviews require the current shared kernel")
                from .approval_review import execute_approval_review
                return execute_approval_review(kernel, **kwargs)
            if operation in {"admit_interactive_voice", "execute_interactive_voice"}:
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("voice calls require the current shared kernel")
                from .interactive_voice import admit_voice_effect, execute_voice_effect
                if operation == "admit_interactive_voice":
                    return admit_voice_effect(kernel, operation=kwargs.pop("voice_operation"), **kwargs)
                return execute_voice_effect(kernel, **kwargs)
            if operation == "reconfiguration_live_task_count":
                if _is_current_task_kernel(kernel):
                    return kernel.reconfiguration_live_task_count()
                return len(kernel.task_store.list_live_execution_ids())
            if operation == "issue_standard_task_port":
                evidence = kwargs["evidence"]
                kernel._standard_port_authority.resolve_task(
                    evidence,
                    kernel=kernel,
                )
                task_port = WorkbenchV2TaskPort()
                with lock:
                    if kernel not in issued:
                        raise KernelDormantError("production kernel is dormant")
                    task_port_roots[task_port] = (kernel, evidence)
                return task_port
            if operation == "issue_standard_control_port":
                evidence = kwargs["evidence"]
                kernel._standard_port_authority.resolve_control(
                    evidence,
                    kernel=kernel,
                )
                control_port = WorkbenchV2ControlPort()
                with lock:
                    if kernel not in issued:
                        raise KernelDormantError("production kernel is dormant")
                    control_port_roots[control_port] = (kernel, evidence)
                return control_port
            if operation == "dispatch_trusted_host_task":
                caller = kwargs["caller"]
                if type(caller) is not StandardTaskCallerGrant:
                    raise KernelDormantError(
                        "trusted host Task caller grant is invalid"
                    )
                if _is_current_task_kernel(kernel):
                    return kernel.task_port_service.dispatch(kwargs["payload"], caller=caller,
                        **({key: kwargs[key] for key in ("tool_attachment", "plugin_plan", "beichen_skill_access")
                            if kwargs.get(key) is not None}))
                if kwargs.get("beichen_skill_access") is not None:
                    raise KernelDormantError("legacy Task runtime cannot scope shared Skill material")
                if kwargs.get("plugin_plan") is not None:
                    raise KernelDormantError("legacy Task runtime cannot admit component plugin plans")
                if kwargs.get("tool_attachment") is not None:
                    raise KernelDormantError("legacy Task runtime cannot borrow temporary tools")
                return dispatch_standard_task_request(
                    kwargs["payload"],
                    caller=caller,
                    admission=kernel.composition.admission,
                    task_store=kernel.task_store,
                    final_store=kernel.final_store,
                    lifecycle=kernel.composition.lifecycle,
                    control_settings=kernel.control_settings,
                    clock=kernel.composition.lease_manager._wall_clock,
                    resolution_hints=kernel._standard_task_resolution_hints,
                )
            if operation == "trusted_task_binding":
                if _is_current_task_kernel(kernel):
                    return kernel.trusted_task_binding(kwargs["execution_id"])
                view = kernel.composition.lifecycle.read_lifecycle_view(
                    kwargs["execution_id"]
                )
                execution = view.task_execution
                return (
                    execution.origin,
                    execution.task_port_ref,
                    execution.external_task_ref,
                )
            if operation == "read_trusted_component_delivered_image":
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("component image read requires the current task kernel")
                from .component_delivered_images import read_component_delivered_image
                return read_component_delivered_image(task_port=kernel.task_port_service,
                    artifact_store=kernel.artifact_store, caller=kwargs["caller"], request=kwargs["request"])
            if operation == "dispatch_trusted_local_task_projection":
                if not _is_current_task_kernel(kernel):
                    raise KernelDormantError("local current task projection is unavailable")
                from .task_runtime_projection import dispatch_local_task_projection
                return dispatch_local_task_projection(kernel.task_port_service,
                    operation=kwargs["operation_name"], scope=kwargs["scope"], payload=kwargs["payload"])
            if operation == "record_task_release_probe":
                if _is_current_task_kernel(kernel):
                    return None
                task_driver = kernel._task_driver
                if type(task_driver) is not _TaskRuntimeDriver:
                    return None
                task_driver.record_release_probe(
                    kwargs["execution_id"],
                    resource=kwargs["resource"],
                    phase=kwargs["phase"],
                    outcome=kwargs["outcome"],
                )
                return None
            if operation == "provider_reconcile":
                assert binding is not None
                return binding.require_executor().reconcile(**kwargs)
            if operation == "provider_dispatch":
                assert binding is not None
                return binding.require_executor().dispatch_claimed(**kwargs)
            if operation == "ocr_chat_inline":
                if _is_current_task_kernel(kernel):
                    return kernel.execute_ocr_chat_inline(**kwargs)
                assert binding is not None
                return binding.require_executor().execute_ocr_chat_inline(**kwargs)
            if operation == "ocr_chat_complete":
                if _is_current_task_kernel(kernel):
                    return kernel.complete_ocr_chat_inline(**kwargs)
                assert binding is not None
                binding.require_executor().complete_ocr_chat_inline(**kwargs)
                return None
            if operation == "compose_web":
                kernel.compose_web_runtime(**kwargs)
                return KernelWebRuntimeHandle.create(kwargs["execution_id"])
            if operation == "compose_tools":
                kernel.compose_tool_runtime(**kwargs)
                return None
            if operation == "execute_web":
                gateway = kernel.web_gateway(kwargs["execution_id"])
                return gateway.execute(**kwargs["gateway_call"])
            if operation == "finalize":
                assert binding is not None
                executor = binding.require_executor()
                return kernel.finalization_controller(
                    kwargs["execution_id"]
                ).finalize(
                    kwargs["execution_id"],
                    release_task_session=executor.release_task_session,
                )
            if operation == "inspect_tool_closure":
                execution_id = kwargs["execution_id"]
                controller = kernel.finalization_controller(execution_id)
                view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
                b05_state = kernel.composition.b05_codec.read_fold(
                    kernel.composition.lifecycle,
                    execution_id,
                )
                _budget, _budget_head, budget_state = controller._read_budget(
                    kernel.composition.lifecycle,
                    view,
                    require_no_active_reservations=False,
                )
                effects, _evidence, _artifacts, _errors, b09_head, b12_head = (
                    controller._read_tools(
                        kernel.composition.lifecycle,
                        view,
                        b05_state,
                        budget_state,
                    )
                )
                return KernelToolClosureSummary(
                    execution_id=execution_id,
                    executed=tuple(item.executed for item in effects),
                    b09_head_sha256=b09_head,
                    b12_head_sha256=b12_head,
                )
            raise KernelDormantError(
                "production application operation is not exposed"
            )

    def invoke_standard_task_port(
        port: object,
        *,
        payload: Mapping[str, object],
    ) -> StandardTaskResponse:
        with lock:
            port_binding = task_port_roots.get(port)
            if port_binding is None:
                kernel = None
                evidence = None
            else:
                kernel, evidence = port_binding
            active = kernel in issued if kernel is not None else False
        if (
            type(port) is not WorkbenchV2TaskPort
            or kernel is None
            or evidence is None
            or not active
        ):
            raise KernelDormantError("standard Task port is dormant")
        with kernel._application_operation_scope():
            caller = kernel._standard_port_authority.resolve_task(
                evidence,
                kernel=kernel,
            )
            if _is_current_task_kernel(kernel):
                return kernel.task_port_service.dispatch(payload, caller=caller)
            return dispatch_standard_task_request(
                payload,
                caller=caller,
                admission=kernel.composition.admission,
                task_store=kernel.task_store,
                final_store=kernel.final_store,
                lifecycle=kernel.composition.lifecycle,
                control_settings=kernel.control_settings,
                clock=kernel.composition.lease_manager._wall_clock,
                resolution_hints=kernel._standard_task_resolution_hints,
            )

    def invoke_standard_control_port(
        port: object,
        *,
        payload: Mapping[str, object],
    ) -> StandardControlResponse:
        with lock:
            port_binding = control_port_roots.get(port)
            if port_binding is None:
                kernel = None
                evidence = None
            else:
                kernel, evidence = port_binding
            active = kernel in issued if kernel is not None else False
        if (
            type(port) is not WorkbenchV2ControlPort
            or kernel is None
            or evidence is None
            or not active
        ):
            raise KernelDormantError("standard Control port is dormant")
        with kernel._application_operation_scope():
            caller = kernel._standard_port_authority.resolve_control(
                evidence,
                kernel=kernel,
            )
            if _is_current_task_kernel(kernel):
                return kernel.control_port_service.dispatch(payload, caller=caller)
            task_driver = kernel._task_driver
            if type(task_driver) is not _TaskRuntimeDriver:
                raise KernelDormantError("Task runtime driver is not composed")
            return dispatch_standard_control_request(
                payload,
                caller=caller,
                control_settings=kernel.control_settings,
                task_store=kernel.task_store,
                final_store=kernel.final_store,
                lifecycle=kernel.composition.lifecycle,
                budget=kernel.composition.budget_governor,
                scheduler=kernel.scheduler,
                provider_health=kernel._provider_runtime.health,
                clock=kernel.composition.lease_manager._wall_clock,
                resolution_hints=kernel._standard_task_resolution_hints,
                timing_capture_arm=task_driver.arm_timing_capture,
                timing_capture_reader=task_driver.read_timing_capture,
                timing_observation_scope=task_driver.timing_observation_scope,
                task_progress_reader=task_driver.read_progress,
                worker_failure_reader=task_driver.read_worker_failures,
            )

    def issue(**kwargs) -> WorkbenchV2ApplicationPort:
        from .task_runtime_kernel import CurrentTaskProductionConfiguration, CurrentTaskProductionKernel

        composition = kwargs.get("composition")
        control_plane_plan = kwargs.get("control_plane_plan")
        task_store = getattr(composition, "task_store", None)
        data_key = os.path.normcase(
            str(_canonical_root(
                composition.data_root if type(composition) is CurrentTaskProductionConfiguration
                else getattr(task_store, "data_root", ".")
            ))
        )
        config_key = os.path.normcase(
            str(_canonical_root(getattr(control_plane_plan, "config_dir", ".")))
        )
        with lock:
            if occupied(roots_by_data.get(data_key)) or occupied(
                roots_by_config.get(config_key)
            ):
                raise KernelConflictError(
                    "one production kernel already owns this data or config root"
                )
            ticket = object()
            pending[id(ticket)] = ticket
            # Reserve both independent single-fact roots before any fallible
            # construction.  A second constructor must not pass the check while
            # this ticket is outside the broker lock.
            roots_by_data[data_key] = ticket
            roots_by_config[config_key] = ticket
        try:
            kernel_type = (CurrentTaskProductionKernel
                           if type(composition) is CurrentTaskProductionConfiguration
                           else WorkbenchV2ProductionKernel)
            kernel = kernel_type(_ticket=ticket, **kwargs)
        except _KernelConstructorRootPoisoned as constructor_error:
            poisoned = {
                "constructor_error": constructor_error,
                "reason": "provider_start_compensation_uncertain",
            }
            with lock:
                pending.pop(id(ticket), None)
                roots_by_data[data_key] = poisoned
                roots_by_config[config_key] = poisoned
            raise KernelConflictError(
                "production kernel construction failed and provider cleanup was incomplete"
            ) from constructor_error
        except Exception:
            with lock:
                release_reservation(
                    ticket=ticket,
                    data_key=data_key,
                    config_key=config_key,
                )
            raise
        with lock:
            if (
                roots_by_data.get(data_key) is not ticket
                or roots_by_config.get(config_key) is not ticket
            ):
                release_reservation(
                    ticket=ticket,
                    data_key=data_key,
                    config_key=config_key,
                )
                raise KernelConflictError(
                    "production kernel root reservation changed before publication"
                )
            issued.add(kernel)
            reference = weakref.ref(kernel)
            roots_by_data[data_key] = reference
            roots_by_config[config_key] = reference
        try:
            kernel._activate()
        except Exception as activation_error:
            cleanup_error: Exception | None = None
            rollback = getattr(kernel, "_rollback_activation", None)
            if callable(rollback):
                try:
                    rollback()
                except Exception as error:
                    cleanup_error = error
            # Construction has published a root and activation may already
            # have claimed physical authorities.  Keep both roots permanently
            # occupied for this process even if the partial object is later
            # collected; only a clean process restart may recover them.
            poisoned = {
                "kernel": kernel,
                "activation_error": activation_error,
                "cleanup_error": cleanup_error,
            }
            with lock:
                issued.discard(kernel)
                if roots_by_data.get(data_key) is reference:
                    roots_by_data[data_key] = poisoned
                if roots_by_config.get(config_key) is reference:
                    roots_by_config[config_key] = poisoned
            if cleanup_error is not None:
                raise KernelConflictError(
                    "production kernel activation failed and compensation was incomplete"
                ) from cleanup_error
            raise activation_error
        return publish_application_port(kernel)

    def broker_snapshot_is_exact(
        kernel: object,
        capability: _KernelTerminalRetirementCapability,
    ) -> bool:
        if (
            type(capability) is not _KernelTerminalRetirementCapability
            or capability.kernel_ref() is not kernel
            or capability.thread_id != threading.get_ident()
            or kernel not in issued
        ):
            return False
        data_reference = roots_by_data.get(capability.data_key)
        config_reference = roots_by_config.get(capability.config_key)
        if (
            not isinstance(data_reference, weakref.ReferenceType)
            or data_reference() is not kernel
            or not isinstance(config_reference, weakref.ReferenceType)
            or config_reference() is not kernel
        ):
            return False
        current_application_ports = tuple(
            port for port, owner in application_roots.items() if owner is kernel
        )
        current_task_bindings = tuple(
            (port, binding)
            for port, binding in task_port_roots.items()
            if binding[0] is kernel
        )
        current_control_bindings = tuple(
            (port, binding)
            for port, binding in control_port_roots.items()
            if binding[0] is kernel
        )
        record = composition_bindings.get(capability.composition_binding)
        return bool(
            len(current_application_ports) == 1
            and set(current_application_ports) == set(capability.application_ports)
            and len(current_task_bindings) == len(capability.task_port_bindings)
            and {port for port, _binding in current_task_bindings}
            == {port for port, _binding in capability.task_port_bindings}
            and all(
                task_port_roots.get(port) is binding
                for port, binding in capability.task_port_bindings
            )
            and len(current_control_bindings)
            == len(capability.control_port_bindings)
            and {port for port, _binding in current_control_bindings}
            == {port for port, _binding in capability.control_port_bindings}
            and all(
                control_port_roots.get(port) is binding
                for port, binding in capability.control_port_bindings
            )
            and record is capability.composition_record
            and isinstance(record, dict)
            and isinstance(record.get("kernel"), weakref.ReferenceType)
            and record["kernel"]() is kernel
            and isinstance(record.get("composition"), weakref.ReferenceType)
            and record["composition"]() is getattr(kernel, "composition", None)
        )

    def issue_terminal_retirement_capability(
        kernel: object,
        *,
        completed_execution_ids: tuple[str, ...],
    ) -> _KernelTerminalRetirementCapability:
        with lock:
            if (
                kernel not in issued
                or getattr(kernel, "_phase", None) != _KERNEL_PHASE_RETIRING
                or tuple(sorted(set(completed_execution_ids)))
                != completed_execution_ids
            ):
                raise KernelConflictError(
                    "kernel terminal retirement issuer is invalid"
                )
            data_key = os.path.normcase(
                str(_canonical_root(kernel.task_store.data_root))
            )
            config_key = os.path.normcase(
                str(_canonical_root(kernel.control_settings._store.config_dir))
            )
            application_ports = tuple(
                port
                for port, owner in application_roots.items()
                if owner is kernel
            )
            task_bindings = tuple(
                (port, binding)
                for port, binding in task_port_roots.items()
                if binding[0] is kernel
            )
            control_bindings = tuple(
                (port, binding)
                for port, binding in control_port_roots.items()
                if binding[0] is kernel
            )
            composition_candidates = tuple(
                (token, record)
                for token, record in composition_bindings.items()
                if isinstance(record.get("kernel"), weakref.ReferenceType)
                and record["kernel"]() is kernel
            )
            if (
                len(application_ports) != 1
                or len(composition_candidates) != 1
                or composition_candidates[0][0]
                is not kernel.composition._kernel_binding
            ):
                raise KernelConflictError(
                    "kernel terminal retirement broker graph is incomplete"
                )
            capability = _KernelTerminalRetirementCapability(
                kernel=kernel,
                completed_execution_ids=completed_execution_ids,
                data_key=data_key,
                config_key=config_key,
                application_ports=application_ports,
                task_port_bindings=task_bindings,
                control_port_bindings=control_bindings,
                composition_binding=composition_candidates[0][0],
                composition_record=composition_candidates[0][1],
            )
            if not broker_snapshot_is_exact(kernel, capability):
                raise KernelConflictError(
                    "kernel terminal retirement broker snapshot is unstable"
                )
            return capability

    def preflight_terminal_retirement(
        kernel: object,
        capability: _KernelTerminalRetirementCapability,
    ) -> None:
        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise KernelConflictError(
                "kernel terminal retirement capability is unavailable"
            )
        validate(capability, component="kernel_broker")
        with lock:
            if not broker_snapshot_is_exact(kernel, capability):
                raise KernelConflictError(
                    "kernel terminal retirement broker graph changed"
                )

    def retire_issuer_claims(
        kernel: object,
        capability: _KernelTerminalRetirementCapability,
    ) -> None:
        preflight_terminal_retirement(kernel, capability)
        with lock:
            if not broker_snapshot_is_exact(kernel, capability):
                raise KernelConflictError(
                    "kernel terminal retirement broker graph changed"
                )
            for port in capability.application_ports:
                application_roots.pop(port, None)
            for port, _binding in capability.task_port_bindings:
                task_port_roots.pop(port, None)
            for port, _binding in capability.control_port_bindings:
                control_port_roots.pop(port, None)
            composition_bindings.pop(capability.composition_binding, None)
            data_reference = roots_by_data.get(capability.data_key)
            config_reference = roots_by_config.get(capability.config_key)
            if isinstance(data_reference, weakref.ReferenceType) and (
                data_reference() is kernel
            ):
                roots_by_data.pop(capability.data_key, None)
            if isinstance(config_reference, weakref.ReferenceType) and (
                config_reference() is kernel
            ):
                roots_by_config.pop(capability.config_key, None)
            issued.discard(kernel)

    def retire_current_issuer(kernel: object) -> None:
        with lock:
            if (not _is_current_task_kernel(kernel) or kernel not in issued
                    or kernel._phase != _KERNEL_PHASE_STOPPED
                    or not _v2_owned_runtime_is_unclaimed(kernel._provider_runtime)):
                raise KernelConflictError("current kernel retirement is not quiescent")
            for ports in (application_roots, task_port_roots, control_port_roots):
                for port, binding in tuple(ports.items()):
                    bound = binding[0] if isinstance(binding, tuple) else binding
                    if bound is kernel:
                        ports.pop(port, None)
            for roots in (roots_by_data, roots_by_config):
                for key, reference in tuple(roots.items()):
                    if isinstance(reference, weakref.ReferenceType) and reference() is kernel:
                        roots.pop(key, None)
            issued.discard(kernel)

    return (
        issue,
        consume,
        is_issued,
        issue_composition_binding,
        composition_is_exact,
        bind_composition_tool_ports,
        composition_tool_ports_are_exact,
        invoke_application_port,
        invoke_standard_task_port,
        invoke_standard_control_port,
        issue_terminal_retirement_capability,
        preflight_terminal_retirement,
        retire_issuer_claims,
        retire_current_issuer,
    )


(
    create_workbench_v2_production_kernel,
    _consume_kernel_ticket,
    _kernel_is_issued,
    _issue_composition_kernel_binding,
    _composition_kernel_binding_is_exact,
    _bind_composition_kernel_tool_ports,
    _composition_kernel_tool_ports_are_exact,
    _invoke_kernel_application_port,
    _invoke_standard_task_port,
    _invoke_standard_control_port,
    _issue_kernel_terminal_retirement_capability,
    _preflight_kernel_terminal_retirement,
    _retire_kernel_issuer_claims,
    _retire_current_kernel_issuer,
) = _build_kernel_issuer_broker()


class _KernelChildRuntimeIssuer:
    __slots__ = (
        "_claimed",
        "_adapter_issued",
        "_kernel",
        "_lock",
        "_sealed",
        "binding_sha256",
        "__weakref__",
    )

    def __init__(self, kernel: "WorkbenchV2ProductionKernel") -> None:
        object.__setattr__(self, "_sealed", False)
        self._kernel = kernel
        self._claimed = False
        self._adapter_issued = False
        self._lock = threading.RLock()
        self.binding_sha256 = canonical_sha256(
            {
                "kind": "b08.child-runtime.kernel-owner",
                "data_root": str(kernel.task_store.data_root),
                "composition_id": id(kernel.composition),
            }
        )
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("Child runtime issuer is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Child runtime issuer cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child runtime issuer cannot be copied")

    def __reduce__(self):
        raise TypeError("Child runtime issuer cannot be serialized")

    def _claim_once(self) -> None:
        with self._lock:
            if self._claimed:
                raise KernelConflictError("Child runtime issuer was already consumed")
            object.__setattr__(self, "_claimed", True)

    def _rollback_activation_claim(self) -> None:
        with self._lock:
            if (
                not self._kernel._activation_is_open()
                or not self._claimed
            ):
                raise KernelConflictError("Child runtime issuer rollback is invalid")
            object.__setattr__(self, "_adapter_issued", False)
            object.__setattr__(self, "_claimed", False)


class KernelMainChildExecutionAuthority:
    """Issues spawn authority from the kernel clock and exact current Main lease."""

    __slots__ = (
        "_inflight_requests",
        "_kernel",
        "_lock",
        "_raw_issuer",
        "_sealed",
        "__weakref__",
    )

    def __init__(self, kernel: "WorkbenchV2ProductionKernel") -> None:
        object.__setattr__(self, "_sealed", False)
        self._kernel = kernel
        self._raw_issuer: object | None = None
        self._inflight_requests: set[str] = set()
        self._lock = threading.RLock()
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("Main Child execution authority is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Main Child execution authority cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Main Child execution authority cannot be copied")

    def __reduce__(self):
        raise TypeError("Main Child execution authority cannot be serialized")

    def _bind_raw_issuer(self, raw_issuer: object) -> None:
        if self._raw_issuer is not None:
            raise KernelConflictError("Main Child spawn issuer is already bound")
        if not callable(getattr(raw_issuer, "issue", None)):
            raise KernelConflictError("B08 Main Child spawn issuer is foreign")
        object.__setattr__(self, "_raw_issuer", raw_issuer)

    def _rollback_raw_issuer(self, raw_issuer: object) -> None:
        if self._raw_issuer is not raw_issuer:
            raise KernelConflictError("Main Child spawn issuer rollback is foreign")
        object.__setattr__(self, "_raw_issuer", None)

    def read_current_time_unix_ms(self, task_execution_id: str) -> int:
        """Read the durable same-root wall-clock high-water for B08."""

        kernel = self._kernel
        if kernel._sealed:
            kernel._assert_integrity()
        elif not kernel._activation_is_open():
            raise KernelDormantError("Child current-time authority is dormant")
        value = kernel.composition.lease_manager.observed_wall_clock_high_water(
            task_execution_id
        )
        if type(value) is not int or value < 0:
            raise KernelDormantError("Child current-time authority is corrupt")
        return value

    def issue(self, request: ChildSpawnRequest) -> ChildSpawnAuthorization:
        """No caller clock, lease fence, or generation is accepted."""

        self._kernel._assert_integrity()
        if type(request) is not ChildSpawnRequest or self._raw_issuer is None:
            raise KernelDormantError(
                "Main Child execution authority is not production-composed"
            )
        lifecycle = self._kernel.composition.lifecycle
        view = lifecycle.read_lifecycle_view(request.task_execution_id)
        session = view.current_session
        trusted_now = self.read_current_time_unix_ms(request.task_execution_id)
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or request.proposed_by
            != AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            or session is None
            or session.owner != request.proposed_by
            or session.generation != view.generation
            or session.lease_generation != view.generation
            or request.proposed_at_unix_ms > trusted_now
            or trusted_now >= session.lease_deadline_unix_ms
        ):
            raise KernelConflictError(
                "Child proposal lacks the live kernel-observed Main execution"
            )
        managed_policy = self._kernel.managed_child_policy(
            execution_id=view.execution_id,
        )
        if not managed_policy.delegation_enabled:
            from .delegation import ChildDelegationDisabledError

            raise ChildDelegationDisabledError(
                "Child delegation is disabled by managed settings"
            )
        if (
            request.allocation.proposed_model_option_ref
            not in managed_policy.allowed_model_refs
            or (
                managed_policy.child_model_selection_policy
                is ChildModelSelectionPolicy.CONTROLLER_PREFERRED_ORDER
                and request.allocation.proposed_model_option_ref
                != managed_policy.allowed_model_refs[0]
            )
            or not set(request.capability_subset).issubset(
                managed_policy.parent_capabilities
            )
        ):
            raise KernelConflictError(
                "Child proposal exceeds the managed route or capability policy"
            )
        allocation_authority = self._kernel._child_allocation_authority
        if type(allocation_authority) is not _KernelChildAllocationAuthority:
            raise KernelDormantError("Child allocation authority is not composed")
        allocation_authority._approved_binding(
            request,
            generation=view.generation,
        )
        request_sha256 = request.request_sha256
        with self._lock:
            if request_sha256 in self._inflight_requests:
                raise KernelConflictError(
                    "Child spawn authority is already being issued"
                )
            self._inflight_requests.add(request_sha256)
        try:
            fence = EffectLeaseFence(
                task_execution_id=view.execution_id,
                session_id=session.session_id,
                lease_id=session.lease_id,
                lease_owner_ref=session.lease_owner_ref,
                generation=view.generation,
                ledger_sequence=view.head_sequence,
                lease_deadline_unix_ms=session.lease_deadline_unix_ms,
            )
            authorization = self._raw_issuer.issue(
                request,
                lease_fence=fence,
                lease_owner_ref=session.lease_owner_ref,
            )
            commit_now = self.read_current_time_unix_ms(request.task_execution_id)
            commit_view = lifecycle.read_lifecycle_view(request.task_execution_id)
            commit_session = commit_view.current_session
            if (
                type(authorization) is not ChildSpawnAuthorization
                or authorization.request_sha256 != request_sha256
                or authorization.generation != view.generation
                or authorization.main_session_id != session.session_id
                or authorization.main_lease_id != session.lease_id
                or authorization.lease_owner_ref != session.lease_owner_ref
                or request.proposed_at_unix_ms > authorization.issued_at_unix_ms
                or authorization.issued_at_unix_ms < trusted_now
                or authorization.issued_at_unix_ms > commit_now
                or commit_now >= authorization.lease_deadline_unix_ms
                or authorization.lease_deadline_unix_ms
                != session.lease_deadline_unix_ms
                or commit_session is None
                or commit_view.task_execution.lifecycle_state
                is not TaskLifecycleState.ACTIVE
                or commit_view.generation != view.generation
                or commit_session != session
            ):
                raise KernelDormantError(
                    "B08 issuer returned authority outside the kernel execution fence"
                )
        except Exception:
            with self._lock:
                self._inflight_requests.discard(request_sha256)
            raise
        return authorization

    def _release_issue(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> None:
        """Release the in-memory claim after the spawn attempt leaves issuance."""

        if (
            type(request) is not ChildSpawnRequest
            or type(authorization) is not ChildSpawnAuthorization
            or authorization.request_sha256 != request.request_sha256
        ):
            raise KernelConflictError("Child authorization release is foreign")
        with self._lock:
            if request.request_sha256 not in self._inflight_requests:
                raise KernelConflictError("Child authorization is not in flight")
            self._inflight_requests.remove(request.request_sha256)


class _KernelB12FinalizationAuthority:
    __slots__ = (
        "_authority",
        "_final_store",
        "_kernel",
        "_lifecycle",
        "_sealed",
        "_task_store",
        "execution_id",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        kernel: "WorkbenchV2ProductionKernel",
        execution_id: str,
        authority: _B12WebFinalizationAuthority,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        self._kernel = kernel
        self._task_store = kernel.task_store
        self._lifecycle = kernel.composition.lifecycle
        self._final_store = kernel.final_store
        self.execution_id = execution_id
        self._authority = authority
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("B12 finalization binding is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("B12 finalization binding cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("B12 finalization binding cannot be copied")

    def __reduce__(self):
        raise TypeError("B12 finalization binding cannot be serialized")


class _KernelFinalizationResolver:
    __slots__ = (
        "_final_store",
        "_identity_allocator",
        "_kernel",
        "_lifecycle",
        "_sealed",
        "_task_store",
        "__weakref__",
    )

    def __init__(self, kernel: "WorkbenchV2ProductionKernel") -> None:
        object.__setattr__(self, "_sealed", False)
        self._kernel = kernel
        self._task_store = kernel.task_store
        self._lifecycle = kernel.composition.lifecycle
        self._final_store = kernel.final_store
        self._identity_allocator = kernel.composition.admission.identity_allocator
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("finalization resolver is immutable")
        object.__setattr__(self, name, value)

    def verify_candidate(self, candidate: FinalLedgerCandidate) -> None:
        if type(candidate) is not FinalLedgerCandidate:
            raise KernelConflictError("FinalLedger candidate type is foreign")
        controller = self._kernel.finalization_controller(
            candidate.task_execution_id
        )
        controller.verify_candidate_for_recovery(candidate)

    def release_candidate_session(self, execution_id: str) -> None:
        """Retire the exact physical Main session before terminal recovery."""

        if not isinstance(execution_id, str) or not execution_id:
            raise KernelConflictError(
                "candidate recovery physical release lacks an execution identity"
            )
        binding = self._kernel._provider_binding
        if binding is None:
            raise KernelDormantError(
                "candidate recovery lacks the canonical provider runtime"
            )
        binding.require_executor().release_task_session(execution_id)


class _KernelChildAllocationAuthority:
    __slots__ = ("_issued", "_kernel", "_lock", "_sealed", "__weakref__")

    def __init__(self, kernel: "WorkbenchV2ProductionKernel") -> None:
        object.__setattr__(self, "_sealed", False)
        self._kernel = kernel
        self._issued: dict[int, CanonicalChildAllocationProof] = {}
        self._lock = threading.RLock()
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("Child allocation authority is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Child allocation authority cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child allocation authority cannot be copied")

    def __reduce__(self):
        raise TypeError("Child allocation authority cannot be serialized")

    @staticmethod
    def _spawn_intents(
        kernel: "WorkbenchV2ProductionKernel",
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> tuple[ChildSpawnIntent, ...]:
        return _KernelChildAllocationAuthority._spawn_intents_from_transactions(
            kernel.task_store.read_transactions(request.task_execution_id),
            request,
            authorization,
        )

    @staticmethod
    def _spawn_intents_from_transactions(
        transactions,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> tuple[ChildSpawnIntent, ...]:
        values: list[ChildSpawnIntent] = []
        for transaction in transactions:
            for event in transaction.events:
                if event.event_type != SPAWN_INTENT_EVENT:
                    continue
                try:
                    intent = ChildSpawnIntent.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                except ValueError as exc:
                    raise KernelDormantError(
                        "durable B08 spawn intent is corrupt"
                    ) from exc
                if intent.request.assignment_id == request.assignment_id:
                    values.append(intent)
        return tuple(
            item
            for item in values
            if item.request == request and item.authorization == authorization
        )

    def _durable_binding(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
        *,
        require_current_plan: bool = True,
    ) -> tuple[
        ProgressCommittedEventData,
        PlanCommittedEventData,
        ChildSpawnIntent,
    ]:
        kernel = self._kernel
        if (
            type(request) is not ChildSpawnRequest
            or type(authorization) is not ChildSpawnAuthorization
            or authorization.task_execution_id != request.task_execution_id
            or authorization.request_sha256 != request.request_sha256
            or authorization.main_owner != request.proposed_by
        ):
            raise KernelConflictError(
                "Child allocation proof requires one exact authorized request"
            )
        progress, committed = self._approved_binding(
            request,
            generation=authorization.generation,
            require_current_plan=require_current_plan,
        )
        spawn_matches = self._spawn_intents(kernel, request, authorization)
        if len(spawn_matches) != 1:
            raise KernelConflictError(
                "Child provider start lacks one durable B08 spawn intent"
            )
        return progress, committed, spawn_matches[0]

    def _approved_binding(
        self,
        request: ChildSpawnRequest,
        *,
        generation: int,
        require_current_plan: bool = True,
    ) -> tuple[ProgressCommittedEventData, PlanCommittedEventData]:
        kernel = self._kernel
        if type(request) is not ChildSpawnRequest or generation < 1:
            raise KernelConflictError(
                "Child allocation pre-spawn proof requires one exact request"
            )
        fold = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            request.task_execution_id,
        )
        return self._approved_binding_from_fold(
            request,
            generation=generation,
            fold=fold,
            require_current_plan=require_current_plan,
        )

    @staticmethod
    def _approved_binding_from_fold(
        request: ChildSpawnRequest,
        *,
        generation: int,
        fold,
        require_current_plan: bool = True,
    ) -> tuple[ProgressCommittedEventData, PlanCommittedEventData]:
        candidate_allocations = tuple(
            allocation
            for item in fold.decoded_events
            if isinstance(item.body, ProgressCommittedEventData)
            and item.body.continuation.task_execution_id
            == request.task_execution_id
            for allocation in item.body.continuation.child_allocations
            if allocation.candidate_ref == request.allocation.candidate_ref
        )
        if candidate_allocations != (request.allocation,):
            raise KernelConflictError(
                "Child candidate lacks one unique durable B05 allocation"
            )
        progress_matches = tuple(
            item
            for item in fold.decoded_events
            if isinstance(item.body, ProgressCommittedEventData)
            and item.body.continuation.task_execution_id
            == request.task_execution_id
            and item.body.continuation.proposed_by == request.proposed_by
            and item.body.continuation.generation == generation
            and tuple(
                allocation
                for allocation in item.body.continuation.child_allocations
                if allocation.candidate_ref == request.allocation.candidate_ref
            )
            == (request.allocation,)
        )
        if len(progress_matches) != 1:
            raise KernelConflictError(
                "Child request lacks one durable B05-approved allocation"
            )
        progress_event = progress_matches[0]
        progress = progress_event.body
        stable_plan = (
            progress.predecessor_plan_revision_id == progress.new_plan_revision_id
        )
        plan_matches = tuple(
            item
            for item in fold.decoded_events
            if isinstance(item.body, PlanCommittedEventData)
            and item.body.plan.plan_revision_id == progress.new_plan_revision_id
            and item.body.plan.task_execution_id == request.task_execution_id
            and item.body.plan.proposed_by == request.proposed_by
            and item.body.plan.generation_fence == generation
            and (stable_plan or item.body.proposal_sha256 == progress.proposal_sha256)
        )
        if len(plan_matches) != 1:
            raise KernelConflictError(
                "approved Child allocation lacks its exact durable PlanRevision"
            )
        committed_event = plan_matches[0]
        committed = committed_event.body
        if stable_plan:
            closed_matches = tuple(
                item
                for item in fold.decoded_events
                if isinstance(item.body, StepClosedEventData)
                and item.body.step.step_id == progress.step_id
            )
            if (
                not is_autonomous_loop_plan(committed.plan)
                or committed.plan.items[0].state is not PlanItemState.ACTIVE
                or committed.plan.items[0].item_id != progress.plan_item_id
                or progress.controller_item_state != PlanItemState.ACTIVE.value
                or progress.predecessor_plan_revision != committed.plan.revision
                or progress.predecessor_plan_sha256 != committed.plan_sha256
                or committed_event.record.transaction_sequence
                >= progress_event.record.transaction_sequence
                or progress_event.record.generation != generation
                or len(closed_matches) != 1
            ):
                raise KernelConflictError(
                    "stable Child allocation lacks its exact active plan and Step closure"
                )
            closed_event = closed_matches[0]
            closed = closed_event.body
            if (
                closed_event.record.transaction_sequence
                != progress_event.record.transaction_sequence
                or closed_event.record.transaction_sha256
                != progress_event.record.transaction_sha256
                or closed_event.record.event_index >= progress_event.record.event_index
                or closed_event.envelope.aggregate_revision
                >= progress_event.envelope.aggregate_revision
                or closed_event.record.generation != generation
                or closed.step.owner != request.proposed_by
                or closed.step.generation != generation
                or closed.step.plan_revision_id != committed.plan.plan_revision_id
                or closed.active_plan_item_id != progress.plan_item_id
                or closed.new_plan_revision_id != committed.plan.plan_revision_id
                or closed.closure_verification_sha256
                != progress.closure_verification_sha256
            ):
                raise KernelConflictError(
                    "stable Child allocation is not bound to its atomic Step closure"
                )
        latest = latest_plan_revision(fold)
        autonomous_loop = is_autonomous_loop_plan(committed.plan)
        if not autonomous_loop:
            plan_item = next(
                (
                    item
                    for item in committed.plan.items
                    if item.item_id == request.allocation.candidate_ref
                ),
                None,
            )
            if (
                plan_item is None
                or not plan_item.delegation_candidate
                or plan_item.state is not PlanItemState.READY
                or request.allocation.candidate_ref
                not in committed.plan.child_candidate_item_ids
            ):
                raise KernelConflictError(
                    "approved Child allocation is not a Plan child candidate"
                )
        if require_current_plan and (
            latest != committed.plan
            and not (
                autonomous_loop
                and is_autonomous_loop_plan(latest)
                and latest.generation_fence == committed.plan.generation_fence
            )
        ):
            raise KernelConflictError(
                "approved Child allocation belongs to a superseded PlanRevision"
            )
        return progress, committed

    def _durable_binding_from_transactions(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
        *,
        transactions,
    ) -> tuple[
        ProgressCommittedEventData,
        PlanCommittedEventData,
        ChildSpawnIntent,
    ]:
        kernel = self._kernel
        if (
            type(request) is not ChildSpawnRequest
            or type(authorization) is not ChildSpawnAuthorization
            or authorization.task_execution_id != request.task_execution_id
            or authorization.request_sha256 != request.request_sha256
            or authorization.main_owner != request.proposed_by
        ):
            raise KernelConflictError(
                "Child allocation proof requires one exact authorized request"
            )
        stream = kernel.composition.lifecycle._domain_event_view_from_transactions(
            request.task_execution_id,
            transactions,
            event_types=kernel.composition.b05_codec.event_types,
        )
        fold = kernel.composition.b05_codec.fold(stream)
        progress, committed = self._approved_binding_from_fold(
            request,
            generation=authorization.generation,
            fold=fold,
            require_current_plan=True,
        )
        spawn_matches = self._spawn_intents_from_transactions(
            transactions,
            request,
            authorization,
        )
        if len(spawn_matches) != 1:
            raise KernelConflictError(
                "Child provider start lacks one durable B08 spawn intent"
            )
        return progress, committed, spawn_matches[0]

    def issue_fenced(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
        *,
        view,
        trusted_now: int,
        transactions,
    ) -> CanonicalChildAllocationProof:
        """Re-read and issue only while the lease and Task writers remain fenced."""

        progress, committed, intent = self._durable_binding_from_transactions(
            request,
            authorization,
            transactions=transactions,
        )
        session = view.current_session
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or session is None
            or view.generation != authorization.generation
            or session.owner != request.proposed_by
            or session.session_id != authorization.main_session_id
            or session.lease_id != authorization.main_lease_id
            or session.lease_owner_ref != authorization.lease_owner_ref
            or session.generation != authorization.generation
            or session.lease_generation != authorization.generation
            or session.lease_deadline_unix_ms
            != authorization.lease_deadline_unix_ms
            or request.proposed_at_unix_ms > trusted_now
            or authorization.issued_at_unix_ms > trusted_now
            or trusted_now >= authorization.lease_deadline_unix_ms
        ):
            raise KernelConflictError(
                "approved Child allocation is outside the current Main lease"
            )
        values = {
            "schema_version": "1.0",
            "task_execution_id": request.task_execution_id,
            "assignment_id": request.assignment_id,
            "candidate_ref": request.allocation.candidate_ref,
            "generation": authorization.generation,
            "main_owner": request.proposed_by,
            "spawn_request_sha256": request.request_sha256,
            "allocation_sha256": canonical_sha256(request.allocation),
            "spawn_intent_sha256": canonical_sha256(intent),
            "progress_event_sha256": canonical_sha256(progress),
            "continuation_sha256": canonical_sha256(progress.continuation),
            "approved_plan_revision_id": committed.plan.plan_revision_id,
            "approved_plan_sha256": committed.plan_sha256,
            "main_session_id": authorization.main_session_id,
            "main_lease_id": authorization.main_lease_id,
            "lease_owner_ref": authorization.lease_owner_ref,
            "issued_at_unix_ms": authorization.issued_at_unix_ms,
            "lease_deadline_unix_ms": authorization.lease_deadline_unix_ms,
            "issued_head_sequence": view.head_sequence,
            "issued_head_transaction_sha256": view.head_transaction_sha256,
        }
        proof = CanonicalChildAllocationProof(
            **values,
            proof_sha256=canonical_sha256(
                {
                    key: value.model_dump(mode="json")
                    if isinstance(value, WorkbenchV2Contract)
                    else value
                    for key, value in values.items()
                }
            ),
        )
        with self._lock:
            self._issued[id(proof)] = proof
        return proof

    def issue(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> CanonicalChildAllocationProof:
        kernel = self._kernel
        kernel._assert_integrity()
        view = kernel.composition.lifecycle.read_lifecycle_view(
            request.task_execution_id
        )
        session = view.current_session
        main_authority = kernel._child_main_authority
        if type(main_authority) is not KernelMainChildExecutionAuthority:
            raise KernelDormantError("Child Main authority is not composed")
        trusted_now = main_authority.read_current_time_unix_ms(
            request.task_execution_id
        )
        if (
            session is None
            or view.generation != authorization.generation
            or session.owner != request.proposed_by
            or session.session_id != authorization.main_session_id
            or session.lease_id != authorization.main_lease_id
            or session.lease_owner_ref != authorization.lease_owner_ref
            or session.generation != authorization.generation
            or session.lease_deadline_unix_ms
            != authorization.lease_deadline_unix_ms
            or authorization.issued_at_unix_ms > trusted_now
            or trusted_now >= authorization.lease_deadline_unix_ms
        ):
            raise KernelConflictError(
                "approved Child allocation is outside the current Main lease"
            )
        progress, committed, intent = self._durable_binding(
            request,
            authorization,
        )
        values = {
            "schema_version": "1.0",
            "task_execution_id": request.task_execution_id,
            "assignment_id": request.assignment_id,
            "candidate_ref": request.allocation.candidate_ref,
            "generation": authorization.generation,
            "main_owner": request.proposed_by,
            "spawn_request_sha256": request.request_sha256,
            "allocation_sha256": canonical_sha256(request.allocation),
            "spawn_intent_sha256": canonical_sha256(intent),
            "progress_event_sha256": canonical_sha256(progress),
            "continuation_sha256": canonical_sha256(progress.continuation),
            "approved_plan_revision_id": committed.plan.plan_revision_id,
            "approved_plan_sha256": committed.plan_sha256,
            "main_session_id": authorization.main_session_id,
            "main_lease_id": authorization.main_lease_id,
            "lease_owner_ref": authorization.lease_owner_ref,
            "issued_at_unix_ms": authorization.issued_at_unix_ms,
            "lease_deadline_unix_ms": authorization.lease_deadline_unix_ms,
            "issued_head_sequence": view.head_sequence,
            "issued_head_transaction_sha256": view.head_transaction_sha256,
        }
        proof = CanonicalChildAllocationProof(
            **values,
            proof_sha256=canonical_sha256(
                {
                    key: value.model_dump(mode="json")
                    if isinstance(value, WorkbenchV2Contract)
                    else value
                    for key, value in values.items()
                }
            ),
        )
        with self._lock:
            self._issued[id(proof)] = proof
        return proof

    def verify(
        self,
        proof: CanonicalChildAllocationProof,
        *,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> bool:
        try:
            with self._lock:
                issued = self._issued.get(id(proof))
            if issued is not proof:
                return False
            progress, committed, intent = self._durable_binding(
                request,
                authorization,
            )
            view = self._kernel.composition.lifecycle.read_lifecycle_view(
                request.task_execution_id
            )
            session = view.current_session
            return bool(
                proof.task_execution_id == request.task_execution_id
                and proof.assignment_id == request.assignment_id
                and proof.candidate_ref == request.allocation.candidate_ref
                and proof.spawn_request_sha256 == request.request_sha256
                and proof.allocation_sha256 == canonical_sha256(request.allocation)
                and proof.spawn_intent_sha256 == canonical_sha256(intent)
                and proof.progress_event_sha256 == canonical_sha256(progress)
                and proof.continuation_sha256
                == canonical_sha256(progress.continuation)
                and proof.approved_plan_revision_id
                == committed.plan.plan_revision_id
                and proof.approved_plan_sha256 == committed.plan_sha256
                and proof.generation == authorization.generation == view.generation
                and session is not None
                and session.owner == request.proposed_by == proof.main_owner
                and session.session_id == proof.main_session_id
                and session.lease_id == proof.main_lease_id
                and session.lease_owner_ref == proof.lease_owner_ref
                and proof.issued_at_unix_ms
                == authorization.issued_at_unix_ms
                and proof.lease_deadline_unix_ms
                == authorization.lease_deadline_unix_ms
                and view.head_sequence >= proof.issued_head_sequence
            )
        except Exception:
            return False

    def verify_historical(
        self,
        proof: CanonicalChildAllocationProof,
        *,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> bool:
        """Verify a proof recovered from an exact durable physical-start fact."""

        try:
            progress, committed, intent = self._durable_binding(
                request,
                authorization,
                require_current_plan=False,
            )
            return bool(
                proof.task_execution_id == request.task_execution_id
                and proof.assignment_id == request.assignment_id
                and proof.candidate_ref == request.allocation.candidate_ref
                and proof.generation == authorization.generation
                and proof.main_owner == request.proposed_by
                and proof.spawn_request_sha256 == request.request_sha256
                and proof.allocation_sha256 == canonical_sha256(request.allocation)
                and proof.spawn_intent_sha256 == canonical_sha256(intent)
                and proof.progress_event_sha256 == canonical_sha256(progress)
                and proof.continuation_sha256
                == canonical_sha256(progress.continuation)
                and proof.approved_plan_revision_id
                == committed.plan.plan_revision_id
                and proof.approved_plan_sha256 == committed.plan_sha256
                and proof.main_session_id == authorization.main_session_id
                and proof.main_lease_id == authorization.main_lease_id
                and proof.lease_owner_ref == authorization.lease_owner_ref
                and proof.issued_at_unix_ms
                == authorization.issued_at_unix_ms
                and proof.lease_deadline_unix_ms
                == authorization.lease_deadline_unix_ms
            )
        except Exception:
            return False


_KERNEL_CHILD_ADAPTER_CAPABILITY = object()


class KernelChildProviderExecutionAdapter:
    """The sole B08 entry over its retained, no-resend Child provider port."""

    __slots__ = (
        "_allocation_authority",
        "_binding",
        "_kernel",
        "_launch_aborts",
        "_lock",
        "_proofs",
        "_raw_port",
        "_sealed",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        kernel: "WorkbenchV2ProductionKernel",
        raw_port: object,
        _capability: object,
    ) -> None:
        from .child_runtime import WorkbenchChildRuntimePort

        object.__setattr__(self, "_sealed", False)
        if (
            _capability is not _KERNEL_CHILD_ADAPTER_CAPABILITY
            or not _kernel_is_issued(kernel)
            or type(raw_port) is not WorkbenchChildRuntimePort
            or raw_port.task_store is not kernel.task_store
            or raw_port._lifecycle is not kernel.composition.lifecycle
            or type(kernel._child_allocation_authority)
            is not _KernelChildAllocationAuthority
        ):
            raise KernelConflictError(
                "Child provider adapter requires the exact kernel-owned B08 port"
            )
        self._kernel = kernel
        self._binding: object | None = None
        self._raw_port = raw_port
        self._allocation_authority = kernel._child_allocation_authority
        self._lock = threading.RLock()
        self._launch_aborts: dict[
            tuple[str, str], ChildRuntimeLaunchAbortReceipt
        ] = {}
        self._proofs: dict[
            tuple[str, str, int], CanonicalChildAllocationProof
        ] = {}
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("Child provider adapter is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Child provider adapter cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child provider adapter cannot be copied")

    def __reduce__(self):
        raise TypeError("Child provider adapter cannot be serialized")

    @property
    def task_store(self) -> TaskExecutionStore:
        self._kernel._assert_integrity()
        return self._kernel.task_store

    @property
    def data_root(self) -> Path:
        return self.task_store.data_root

    def _assert_owned(self) -> None:
        self._kernel._assert_integrity()
        binding = self._binding
        if (
            binding is None
            or self._kernel._child_runtime_binding is not binding
            or getattr(binding, "_runtime_port", None) is not self
        ):
            raise KernelDormantError(
                "Child provider adapter is not the active unique B08 entry"
            )

    def _activate(self, binding: object) -> None:
        if self._binding is not None:
            raise KernelConflictError("Child provider adapter is already active")
        if getattr(binding, "_runtime_port", None) is not self:
            raise KernelConflictError("Child provider adapter binding is foreign")
        object.__setattr__(self, "_binding", binding)

    def _rollback_activation(self, binding: object) -> None:
        if self._binding is not binding:
            raise KernelConflictError("Child provider adapter rollback is foreign")
        object.__setattr__(self, "_binding", None)

    def _launch_intent(
        self,
        launch: ChildRuntimeLaunchRequest,
        *,
        transactions=None,
    ) -> ChildSpawnIntent:
        if type(launch) is not ChildRuntimeLaunchRequest:
            raise KernelConflictError("Child launch request type is foreign")
        context = launch.context
        matches: list[ChildSpawnIntent] = []
        source = (
            self._kernel.task_store.read_transactions(context.task_execution_id)
            if transactions is None
            else transactions
        )
        for transaction in source:
            for event in transaction.events:
                if event.event_type != SPAWN_INTENT_EVENT:
                    continue
                intent = ChildSpawnIntent.model_validate_json(
                    canonical_json_bytes(event.payload)
                )
                if intent.request.assignment_id == context.assignment_id:
                    matches.append(intent)
        if len(matches) != 1:
            raise KernelConflictError(
                "Child launch lacks one durable authorized spawn intent"
            )
        intent = matches[0]
        request = intent.request
        allocation = request.allocation
        if (
            launch.generation != (
                intent.authorization.generation if intent.input_envelope is None
                else intent.input_envelope.generation
            )
            or request.task_execution_id != context.task_execution_id
            or request.assignment_id != context.assignment_id
            or request.proposed_by.identity.as_ref() != context.parent_main_agent
            or allocation.objective != context.delegated_objective
            or allocation.completion_contract != context.completion_contract
            or allocation.proposed_model_option_ref != context.model_option_ref
            or request.capability_subset != context.capability_subset
            or request.input_artifacts != context.input_artifacts
            or intent.input_envelope != context.input_envelope
        ):
            raise KernelConflictError(
                "Child launch escaped its durable approved allocation"
            )
        return intent

    @staticmethod
    def _rejection_reason(*, view, authorization, trusted_now: int):
        if view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return ChildRuntimeLaunchAbortReason.PARENT_CANCELLED
        if view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE:
            return ChildRuntimeLaunchAbortReason.TASK_NOT_ACTIVE
        session = view.current_session
        if (
            session is None
            or view.generation != authorization.generation
            or session.owner != authorization.main_owner
            or session.session_id != authorization.main_session_id
            or session.lease_id != authorization.main_lease_id
            or session.lease_owner_ref != authorization.lease_owner_ref
            or session.generation != authorization.generation
            or session.lease_generation != authorization.generation
            or session.lease_deadline_unix_ms
            != authorization.lease_deadline_unix_ms
        ):
            return ChildRuntimeLaunchAbortReason.MAIN_SESSION_CHANGED
        if (
            authorization.issued_at_unix_ms > trusted_now
            or trusted_now >= authorization.lease_deadline_unix_ms
        ):
            return ChildRuntimeLaunchAbortReason.AUTHORIZATION_EXPIRED
        return None

    @staticmethod
    def _raise_start_rejected(
        *,
        reason: ChildRuntimeLaunchAbortReason,
        view,
        trusted_now: int,
        intent: ChildSpawnIntent,
    ) -> None:
        raise _KernelChildPhysicalStartRejected(
            reason=reason,
            observed_at_unix_ms=trusted_now,
            observed_head_sequence=view.head_sequence,
            observed_head_transaction_sha256=view.head_transaction_sha256,
            spawn_request_sha256=intent.request.request_sha256,
            spawn_intent_sha256=canonical_sha256(intent),
            authorization_sha256=canonical_sha256(intent.authorization),
        )

    @contextmanager
    def _physical_start_scope(
        self,
        raw_port: object,
        launch: ChildRuntimeLaunchRequest,
        *,
        claimed_fact_sha256: str,
    ):
        """Hold the Main lease and Task writer fences through durable Child P."""

        self._assert_owned()
        if raw_port is not self._raw_port or type(claimed_fact_sha256) is not str:
            raise KernelConflictError("Child physical-start verifier is foreign")
        kernel = self._kernel
        task_store = kernel.task_store
        leases = kernel.composition.lease_manager
        execution_id = launch.context.task_execution_id
        with task_store._fresh_runtime_fence():
            with (
                task_store._startup_runtime_fence(),
                _CrossProcessFileLock(leases._lock_path(execution_id)),
            ):
                trusted_now = leases._observe_locked(execution_id, None)
                with _WriterFileLock(task_store._task_lock_path(execution_id)):
                    _ledger, _report, transactions = (
                        task_store._load_live_ledger_locked(execution_id)
                    )
                    view = kernel.composition.lifecycle._view_from_transactions(
                        execution_id,
                        transactions,
                    )
                    intent = self._launch_intent(
                        launch,
                        transactions=transactions,
                    )
                    reason = self._rejection_reason(
                        view=view,
                        authorization=intent.authorization,
                        trusted_now=trusted_now,
                    )
                    if launch.context.task_execution_id != view.execution_id:
                        reason = ChildRuntimeLaunchAbortReason.MAIN_SESSION_CHANGED
                    if reason is not None:
                        self._raise_start_rejected(
                            reason=reason,
                            view=view,
                            trusted_now=trusted_now,
                            intent=intent,
                        )
                    if not raw_port._physical_output_authorization_is_valid(
                        launch, claimed_fact_sha256=claimed_fact_sha256,
                        parent_generation=intent.authorization.generation,
                    ):
                        self._raise_start_rejected(
                            reason=ChildRuntimeLaunchAbortReason.OUTPUT_AUTHORIZATION_INVALID,
                            view=view,
                            trusted_now=trusted_now,
                            intent=intent,
                        )
                    binding = self._binding
                    controller = getattr(binding, "_controller", None)
                    authorization_port = getattr(
                        controller,
                        "authorization_port",
                        None,
                    )
                    if not bool(
                        authorization_port
                        and authorization_port.verify_spawn_authorization(
                            request=intent.request,
                            authorization=intent.authorization,
                            view=view,
                            trusted_now_unix_ms=trusted_now,
                        )
                    ):
                        self._raise_start_rejected(
                            reason=ChildRuntimeLaunchAbortReason.MAIN_SESSION_CHANGED,
                            view=view,
                            trusted_now=trusted_now,
                            intent=intent,
                        )
                    try:
                        proof = self._allocation_authority.issue_fenced(
                            intent.request,
                            intent.authorization,
                            view=view,
                            trusted_now=trusted_now,
                            transactions=transactions,
                        )
                    except KernelConflictError:
                        self._raise_start_rejected(
                            reason=ChildRuntimeLaunchAbortReason.PLAN_SUPERSEDED,
                            view=view,
                            trusted_now=trusted_now,
                            intent=intent,
                        )
                    yield proof, trusted_now
                    identity = raw_port._identity(
                        task_execution_id=execution_id,
                        assignment_id=launch.context.assignment_id,
                        expected_generation=launch.generation,
                    )
                    state = raw_port._store._read_fenced(identity)
                    if (
                        state.claimed is None
                        or canonical_sha256(state.claimed) != claimed_fact_sha256
                        or state.physical_start is None
                        or state.physical_start.allocation_proof_sha256
                        != canonical_sha256(proof)
                    ):
                        raise KernelConflictError(
                            "Child physical start was not committed under its verifier fence"
                        )

    def _launch_abort_receipt(
        self,
        raw_port: object,
        launch: ChildRuntimeLaunchRequest,
        *,
        claimed_fact_sha256: str,
        rejection: _KernelChildPhysicalStartRejected,
    ) -> ChildRuntimeLaunchAbortReceipt:
        self._assert_owned()
        if (
            raw_port is not self._raw_port
            or type(rejection) is not _KernelChildPhysicalStartRejected
            or rejection.spawn_request_sha256
            != self._launch_intent(launch).request.request_sha256
        ):
            raise KernelConflictError("Child launch-abort authority is foreign")
        values = {
            "schema_version": "1.0",
            "task_execution_id": launch.context.task_execution_id,
            "assignment_id": launch.context.assignment_id,
            "attempted_generation": launch.generation,
            "launch_abort_receipt_ref": (
                f"child-launch-abort-{canonical_sha256(launch)[:48]}"
            ),
            "launch_request_sha256": canonical_sha256(launch),
            "claimed_fact_sha256": claimed_fact_sha256,
            "spawn_request_sha256": rejection.spawn_request_sha256,
            "spawn_intent_sha256": rejection.spawn_intent_sha256,
            "authorization_sha256": rejection.authorization_sha256,
            "reason": rejection.reason,
            "observed_head_sequence": rejection.observed_head_sequence,
            "observed_head_transaction_sha256": (
                rejection.observed_head_transaction_sha256
            ),
            "provider_effect_absent": True,
            "outcome_known": True,
            "aborted_at_unix_ms": rejection.observed_at_unix_ms,
        }
        return ChildRuntimeLaunchAbortReceipt(
            **values,
            receipt_sha256=canonical_sha256(
                {
                    **values,
                    "reason": rejection.reason.value,
                }
            ),
        )

    def _record_launch_abort(
        self,
        raw_port: object,
        receipt: ChildRuntimeLaunchAbortReceipt,
    ) -> None:
        self._assert_owned()
        if (
            raw_port is not self._raw_port
            or type(receipt) is not ChildRuntimeLaunchAbortReceipt
            or not raw_port._verify_launch_abort(receipt)
        ):
            raise KernelConflictError("Child launch-abort receipt is not durable")
        key = (receipt.task_execution_id, receipt.assignment_id)
        with self._lock:
            existing = self._launch_aborts.setdefault(key, receipt)
            if existing != receipt:
                raise KernelConflictError("Child launch-abort receipt changed")

    def _historical_physical_start_proof(
        self,
        raw_port: object,
        launch: ChildRuntimeLaunchRequest,
        physical_start: object,
    ) -> CanonicalChildAllocationProof:
        self._assert_owned()
        if raw_port is not self._raw_port:
            raise KernelConflictError("Child historical proof reader is foreign")
        intent = self._launch_intent(launch)
        try:
            proof = CanonicalChildAllocationProof.model_validate_json(
                canonical_json_bytes(physical_start.allocation_proof)
            )
        except (AttributeError, ValueError) as exc:
            raise KernelConflictError(
                "durable Child allocation proof is corrupt"
            ) from exc
        if (
            physical_start.allocation_proof_sha256 != canonical_sha256(proof)
            or not self._allocation_authority.verify_historical(
                proof,
                request=intent.request,
                authorization=intent.authorization,
            )
        ):
            raise KernelConflictError("durable Child allocation proof is foreign")
        return proof

    def ensure_launched(self, request: ChildRuntimeLaunchRequest):
        self._assert_owned()
        return self._raw_port.ensure_launched(
            request,
            physical_start_authority=self,
        )

    def abort_unstarted(
        self,
        request: ChildRuntimeLaunchRequest,
    ) -> ChildRuntimeLaunchAbortReceipt | None:
        """Close a published generation-zero assignment during parent cancel."""

        self._assert_owned()
        try:
            self._raw_port.ensure_launched(
                request,
                physical_start_authority=self,
            )
        except ChildRuntimeLaunchNotExecutedError as exc:
            # A prior durable rejection remains authoritative after cancel or
            # restart. Closure verifies its identity, not a replacement reason.
            return exc.receipt
        return None

    def verify_launch(self, request, lease) -> bool:
        try:
            self._require_proof(
                task_execution_id=request.context.task_execution_id,
                assignment_id=request.context.assignment_id,
                expected_generation=request.generation,
            )
            return bool(self._raw_port.verify_launch(request, lease))
        except Exception:
            return False

    def _require_proof(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> CanonicalChildAllocationProof:
        self._assert_owned()
        key = (task_execution_id, assignment_id, expected_generation)
        state = self._raw_port._store.read(
            self._raw_port._identity(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                expected_generation=expected_generation,
            )
        )
        if state.claimed is None or state.physical_start is None:
            raise KernelConflictError(
                "Child provider operation lacks a durable physical start"
            )
        proof = self._historical_physical_start_proof(
            self._raw_port,
            state.claimed.launch_request,
            state.physical_start,
        )
        with self._lock:
            existing = self._proofs.setdefault(key, proof)
            if existing != proof:
                raise KernelConflictError(
                    "Child allocation proof changed after physical start"
                )
            return existing

    def observe(self, **kwargs):
        self._require_proof(**kwargs)
        return self._raw_port.observe(**kwargs)

    def terminal_report(self, **kwargs):
        self._require_proof(**kwargs)
        return self._raw_port.terminal_report(**kwargs)

    def cancel(self, **kwargs):
        self._require_proof(
            task_execution_id=kwargs["task_execution_id"],
            assignment_id=kwargs["assignment_id"],
            expected_generation=kwargs["expected_generation"],
        )
        return self._raw_port.cancel(**kwargs)

    def cleanup(self, **kwargs):
        if (
            kwargs["expected_generation"] == 0
            and kwargs["session_id"] is None
        ):
            key = (kwargs["task_execution_id"], kwargs["assignment_id"])
            with self._lock:
                abort = self._launch_aborts.get(key)
            if abort is None:
                raise KernelConflictError(
                    "Child not-executed cleanup lacks a launch-abort receipt"
                )
            return self._raw_port._cleanup_launch_abort(abort)
        self._require_proof(
            task_execution_id=kwargs["task_execution_id"],
            assignment_id=kwargs["assignment_id"],
            expected_generation=kwargs["expected_generation"],
        )
        return self._raw_port.cleanup(**kwargs)

    def verify_dispatch(self, lease, receipt) -> bool:
        try:
            self._require_proof(
                task_execution_id=lease.task_execution_id,
                assignment_id=lease.assignment_id,
                expected_generation=lease.generation,
            )
            return bool(self._raw_port.verify_dispatch(lease, receipt))
        except Exception:
            return False

    def verify_completion(self, report) -> bool:
        try:
            self._require_proof(
                task_execution_id=report.task_execution_id,
                assignment_id=report.assignment_id,
                expected_generation=report.runtime_generation,
            )
            return bool(self._raw_port.verify_completion(report))
        except Exception:
            return False

    def verify_observation(self, observation, **kwargs) -> bool:
        try:
            self._require_proof(**kwargs)
            return bool(
                self._raw_port.verify_observation(observation, **kwargs)
            )
        except Exception:
            return False

    def verify_cancel(self, receipt, **kwargs) -> bool:
        try:
            self._require_proof(
                task_execution_id=kwargs["task_execution_id"],
                assignment_id=kwargs["assignment_id"],
                expected_generation=kwargs["expected_generation"],
            )
            return bool(self._raw_port.verify_cancel(receipt, **kwargs))
        except Exception:
            return False

    def verify_cleanup(self, receipt, **kwargs) -> bool:
        try:
            if (
                kwargs["expected_generation"] == 0
                and kwargs["session_id"] is None
            ):
                key = (kwargs["task_execution_id"], kwargs["assignment_id"])
                with self._lock:
                    abort = self._launch_aborts.get(key)
                return bool(
                    abort is not None
                    and self._raw_port._verify_launch_abort_cleanup(
                        receipt,
                        abort,
                    )
                )
            self._require_proof(
                task_execution_id=kwargs["task_execution_id"],
                assignment_id=kwargs["assignment_id"],
                expected_generation=kwargs["expected_generation"],
            )
            return bool(self._raw_port.verify_cleanup(receipt, **kwargs))
        except Exception:
            return False

    def verify_launch_abort(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
    ) -> bool:
        try:
            self._assert_owned()
            key = (task_execution_id, assignment_id)
            with self._lock:
                exact = self._launch_aborts.get(key)
            return bool(
                exact == receipt
                and receipt.task_execution_id == task_execution_id
                and receipt.assignment_id == assignment_id
                and self._raw_port._verify_launch_abort(receipt)
            )
        except Exception:
            return False


def _kernel_child_provider_adapter_is_exact(
    adapter: object,
    raw_port: object,
) -> bool:
    try:
        if type(adapter) is not KernelChildProviderExecutionAdapter:
            return False
        adapter._assert_owned()
        return bool(
            adapter._raw_port is raw_port
            and adapter._kernel._child_runtime_binding is adapter._binding
            and getattr(adapter._binding, "_runtime_port", None) is adapter
        )
    except Exception:
        return False


class _KernelB05ChildSchedulerPort:
    """Private B05-owned callback; it never enters the application facade."""

    __slots__ = ("_kernel", "_scheduler", "_sealed", "__weakref__")

    def __init__(self, kernel: "WorkbenchV2ProductionKernel") -> None:
        object.__setattr__(self, "_sealed", False)
        if (
            not _kernel_is_issued(kernel)
            or not kernel._activation_is_open()
            or kernel.scheduler is not kernel.composition.admission.scheduler
        ):
            raise KernelConflictError("B05 Child scheduler port is foreign")
        self._kernel = kernel
        self._scheduler = kernel.scheduler
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("B05 Child scheduler port is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("B05 Child scheduler port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("B05 Child scheduler port cannot be copied")

    def __reduce__(self):
        raise TypeError("B05 Child scheduler port cannot be serialized")

    def _assert_current(self) -> None:
        kernel = self._kernel
        kernel._assert_integrity()
        if (
            kernel._child_scheduler_port is not self
            or kernel.scheduler is not self._scheduler
            or kernel.scheduler is not kernel.composition.admission.scheduler
        ):
            raise KernelDormantError("B05 Child scheduler port is dormant")

    def _spawn_from_approved_b05(
        self,
        request: ChildSpawnRequest,
    ):
        self._assert_current()
        kernel = self._kernel
        child_binding = kernel._child_runtime_binding
        child_authority = kernel._child_main_authority
        if child_binding is None or child_authority is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        intent = child_binding._controller._spawn_intent(
            request.task_execution_id, request.assignment_id,
        )
        input_envelope = None
        if intent is None:
            _main_session_checkpoint(request.task_execution_id)
            view = kernel.composition.lifecycle.read_lifecycle_view(
                request.task_execution_id,
            )
            kernel._child_allocation_authority._approved_binding(
                request, generation=view.generation,
            )
            with timing_span("child.spawn.input-envelope"):
                input_envelope = child_binding._runtime_port._raw_port._prepare_input_envelope(
                    request,
                )
            _main_session_checkpoint(request.task_execution_id)
            self._assert_current()
        with timing_span("child.spawn.management-lock"):
            with kernel._management_lock:
                with timing_span("child.spawn.saga"):
                    authorization: ChildSpawnAuthorization | None = None

                    def issue_authorization() -> ChildSpawnAuthorization:
                        nonlocal authorization
                        if authorization is not None:
                            raise KernelConflictError(
                                "Child acquisition requested duplicate authorization"
                            )
                        authorization = child_authority.issue(request)
                        return authorization

                    try:
                        return child_binding._controller._try_spawn(
                            request,
                            authorization_factory=issue_authorization,
                            input_envelope=input_envelope,
                        )
                    except Exception as error:
                        if isinstance(error, ChildSagaConflictError):
                            raise KernelConflictError(
                                "B05 Child allocation cannot replay a durable B08 assignment"
                            ) from error
                        raise
                    finally:
                        if authorization is not None:
                            child_authority._release_issue(request, authorization)

    def _reconcile_owned_child(
        self,
        *,
        execution_id: str,
        assignment_id: str,
    ):
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        return child_binding._controller.reconcile_runtime(
            execution_id=execution_id,
            assignment_id=assignment_id,
        )

    def _available_slot_count(self, execution_id: str) -> int:
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        policy = self._kernel.managed_child_policy(
            execution_id=execution_id,
        )
        if not policy.delegation_enabled:
            from .delegation import ChildDelegationDisabledError

            raise ChildDelegationDisabledError(
                "Child delegation was disabled before the next slot acquisition"
            )
        return child_binding._controller.available_slot_count(execution_id)

    def _parent_capabilities(self, execution_id: str) -> tuple[str, ...]:
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        return tuple(sorted(child_binding._controller.parent_capabilities(view)))

    def _recover_owned_children(self, execution_id: str):
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        return child_binding._controller.recover_execution_sagas(execution_id)

    def _maintain_owned_children(self, execution_id: str) -> bool:
        """Run the bounded ordinary-pass Child maintenance path."""

        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        return child_binding._controller.maintain_live_children(execution_id)

    def _deliver_owned_children(self, execution_id: str) -> int:
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        return child_binding._controller.deliver_pending(execution_id)

    def _consume_owned_child(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        child_result_record_id: str,
        child_result_sha256: str,
        review: ParentReviewDisposition,
        lease_fence,
    ):
        self._assert_current()
        child_binding = self._kernel._child_runtime_binding
        if child_binding is None:
            raise KernelDormantError("B08 Child runtime is dormant")
        view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        result = next(
            (
                item
                for item in view.child_results
                if item.assignment_id == assignment_id
            ),
            None,
        )
        if (
            result is None
            or result.child_result_record_id != child_result_record_id
            or canonical_sha256(result) != child_result_sha256
        ):
            raise KernelConflictError(
                "Child semantic review differs from the durable result"
            )
        authorization = child_binding._authorization_port.issue_consume(
            view=view,
            assignment_id=assignment_id,
            review=review,
            lease_fence=lease_fence,
        )
        return child_binding._controller.consume_result(
            execution_id=execution_id,
            assignment_id=assignment_id,
            review=review,
            authorization=authorization,
        )


class WorkbenchV2ProductionKernel:
    """Sole issuer and identity owner for the same-root production graph."""

    __slots__ = (
        "_application_admission_open",
        "_application_condition",
        "_application_operation_count",
        "_application_operation_local",
        "_b12_authorities",
        "_child_allocation_authority",
        "_child_main_authority",
        "_child_runtime",
        "_child_runtime_binding",
        "_child_runtime_issuer",
        "_child_scheduler_port",
        "_child_runtime_staging",
        "_component_identities",
        "_finalization_resolver",
        "_management_lock",
        "_phase",
        "_live_epoch_request",
        "_proposal_projector",
        "_pending_provider_policy",
        "_pending_provider_routes",
        "_provider_binding",
        "_sealed",
        "_startup_coordinator",
        "_startup_lock",
        "_startup_completed",
        "_startup_failure",
        "_standard_port_authority",
        "_standard_task_resolution_hints",
        "_stop_lock",
        "_task_driver",
        "_tool_barrier",
        "_tool_gateway_catalogs",
        "_tool_gateway_descriptor_refs",
        "_tool_gateways",
        "_tool_verifier_ports",
        "_managed_tool_authorities",
        "_managed_tool_backends",
        "_managed_tool_descriptors",
        "_web_gateways",
        "_web_root",
        "_web_runtime_plan",
        "_web_runtimes",
        "_web_services",
        "_web_staged_execution_id",
        "_web_staged_runtime",
        "_web_staging_thread_id",
        "composition",
        "_consultation_delivery_registration",
        "consultation_policies",
        "control_settings",
        "credential_store",
        "effect_queue",
        "final_store",
        "_provider_runtime_host",
        "_provider_runtime_plan",
        "_provider_runtime",
        "_retirement_capability",
        "scheduler",
        "task_store",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        composition: WorkbenchV2ProductionComposition,
        effect_queue: DurableEffectClaimQueue,
        provider_runtime_plan: KernelProviderRuntimePlan,
        provider_routes: tuple[ProviderRuntimeRouteRegistration, ...],
        provider_runtime_host: ProviderRuntimeHost | None = None,
        control_plane_plan: KernelControlPlanePlan,
        standard_port_authority: StandardPortAuthorityRegistry | None = None,
        web_runtime_plan: KernelWebRuntimePlan | None = None,
        tool_backends: Mapping[str, ToolExecutionBackend] | None = None,
        tool_backend_identity_authorities: Mapping[str, object] | None = None,
        provider_policy: ProviderRuntimePolicy | None = None,
        _ticket: object | None = None,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        object.__setattr__(self, "_phase", _KERNEL_PHASE_CONSTRUCTED)
        if not _consume_kernel_ticket(_ticket):
            raise KernelConflictError("production kernel issuer is not trusted")
        resolved_web_plan = web_runtime_plan or KernelWebRuntimePlan()
        try:
            resolved_standard_port_authority = standard_port_authority
            if resolved_standard_port_authority is None:
                resolved_standard_port_authority = (
                    StandardPortAuthorityRegistry().seal()
                )
            if type(resolved_standard_port_authority) is not StandardPortAuthorityRegistry:
                raise StandardPortAuthorityConfigurationError(
                    "standard-port authority registry type is foreign"
                )
            _ = resolved_standard_port_authority.registry_sha256
        except StandardPortAuthorityConfigurationError as error:
            raise KernelConflictError(
                "production kernel standard-port authority is invalid"
            ) from error
        if (
            type(composition) is not WorkbenchV2ProductionComposition
            or not composition._component_graph_ready()
            or composition._kernel_binding is not None
            or type(effect_queue) is not DurableEffectClaimQueue
            or effect_queue.data_root != composition.task_store.data_root
            or type(provider_runtime_plan) is not KernelProviderRuntimePlan
            or not provider_runtime_plan.channels_config.channels
            or not provider_routes
            or any(
                type(item) is not ProviderRuntimeRouteRegistration
                for item in provider_routes
            )
            or type(control_plane_plan) is not KernelControlPlanePlan
            or type(resolved_web_plan) is not KernelWebRuntimePlan
            or type(provider_policy or ProviderRuntimePolicy())
            is not ProviderRuntimePolicy
        ):
            raise KernelConflictError(
                "production kernel dependencies are foreign, dormant, or incomplete"
            )
        if composition.admission.name_catalog is not control_plane_plan.name_catalog:
            raise KernelConflictError(
                "production kernel requires one managed Agent name catalog authority"
            )
        task_store = composition.task_store
        tool_snapshot = composition.tool_registry.management_snapshot
        supplied_tool_backends = dict(tool_backends or {})
        supplied_tool_authorities = dict(
            tool_backend_identity_authorities or {}
        )
        web_descriptors = tuple(
            item
            for item in tool_snapshot.descriptors
            if item.descriptor_ref
            in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        )
        if (
            tool_snapshot.sealed_at_unix_ms
            != resolved_web_plan.registry_sealed_at_unix_ms
            or len(web_descriptors) != 2
            or any(
                item.health.checked_at_unix_ms
                != resolved_web_plan.descriptor_checked_at_unix_ms
                or item.health.state is not resolved_web_plan.availability
                or item.health.reason_code
                != resolved_web_plan.unavailable_reason
                for item in web_descriptors
            )
        ):
            raise KernelConflictError(
                "B07 registry was not sealed from the managed B12 input plan"
            )
        runnable_non_web = {
            item.descriptor_ref: item
            for item in tool_snapshot.descriptors
            if item.descriptor_ref
            not in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
            and item.health.state
            not in {
                ToolAvailabilityState.DORMANT,
                ToolAvailabilityState.UNAVAILABLE,
            }
        }
        expected_authority_refs = {
            item.origin.execution_authority_ref
            for item in runnable_non_web.values()
        }
        if (
            set(supplied_tool_backends) != set(runnable_non_web)
            or any(
                getattr(backend, "descriptor_ref", None) != descriptor_ref
                or any(
                    not callable(getattr(backend, operation, None))
                    for operation in ("query", "execute", "reconcile")
                )
                for descriptor_ref, backend in supplied_tool_backends.items()
            )
            or set(supplied_tool_authorities) != expected_authority_refs
            or any(
                getattr(authority, "authority_ref", None) != authority_ref
                or not callable(
                    getattr(authority, "verify_backend_identity", None)
                )
                for authority_ref, authority in supplied_tool_authorities.items()
            )
            or any(
                not _managed_backend_identity_is_exact(
                    descriptor=descriptor,
                    backend=supplied_tool_backends[descriptor_ref],
                    authority=supplied_tool_authorities[
                        descriptor.origin.execution_authority_ref
                    ],
                )
                for descriptor_ref, descriptor in runnable_non_web.items()
            )
        ):
            raise KernelConflictError(
                "managed non-web backend catalog does not exactly match the sealed registry"
            )
        scheduler = composition.admission.scheduler
        final_store = scheduler._final_store
        if (
            type(task_store) is not TaskExecutionStore
            or scheduler is not composition.admission.scheduler
            or type(final_store) is not FinalLedgerStore
            or final_store.data_root != task_store.data_root
        ):
            raise KernelConflictError(
                "production kernel lacks the exact scheduler/final/runtime root"
            )
        lifecycle = composition.lifecycle
        for authority_ref in (
            B05_PROVIDER_EFFECT_AUTHORITY_REF,
            B05_TOOL_EFFECT_AUTHORITY_REF,
        ):
            registration = lifecycle._effect_start_authorities.get(authority_ref)
            if registration is None or registration.sink is not effect_queue:
                raise KernelConflictError(
                    "B04 effect authority is not bound to the kernel queue"
                )
        if (
            CONSULTATION_OBLIGATION_AUTHORITY_REF
            not in lifecycle._consultation_obligation_verifiers
            or lifecycle._consultation_reply_verifier is None
        ):
            raise KernelConflictError(
                "B04 consultation obligation/reply verification is not composed"
            )
        self.composition = composition
        self.task_store = task_store
        self.scheduler = scheduler
        self.final_store = final_store
        self.effect_queue = effect_queue
        resolved_provider_host = provider_runtime_host
        try:
            if resolved_provider_host is None:
                resolved_provider_host = _prepare_provider_runtime_host(
                    data_root=task_store.data_root,
                    resource_root=provider_runtime_plan.resource_root,
                    model_asset_root=provider_runtime_plan.model_asset_root,
                    runtime_config=provider_runtime_plan.runtime_config,
                    channels_config=provider_runtime_plan.channels_config,
                )
            if (
                type(resolved_provider_host) is not ProviderRuntimeHost
                or not _provider_runtime_host_is_issued(resolved_provider_host)
                or not resolved_provider_host._matches_prepared_plan(
                    data_root=task_store.data_root,
                    resource_root=provider_runtime_plan.resource_root,
                    model_asset_root=provider_runtime_plan.model_asset_root,
                    runtime_config=provider_runtime_plan.runtime_config,
                    channels_config=provider_runtime_plan.channels_config,
                )
            ):
                raise KernelConflictError(
                    "production provider runtime host conflicts with its data-only plan"
                )
            resolved_provider_host._start_for_kernel(self, provider_routes)
        except _ProviderRuntimeHostPoisonedStartAbort as error:
            raise _KernelConstructorRootPoisoned(
                "production provider runtime host start poisoned its kernel roots"
            ) from error
        except _ProviderRuntimeHostCleanStartAbort as error:
            raise KernelConflictError(
                "production provider runtime host could not start"
            ) from error
        except ProviderRuntimeHostError as error:
            raise KernelConflictError(
                "production provider runtime host could not start"
            ) from error
        provider_runtime = resolved_provider_host._runtime
        try:
            settings_store = WorkbenchV2SettingsStore(control_plane_plan.config_dir)

            def child_budget_preflight(settings: WorkbenchV2Settings) -> None:
                validate_child_enabled_budget_policy(
                    composition.budget_policy_resolver.management_policy(),
                    child_slots_per_main=(
                        settings.child_slots_per_main
                        if settings.allowed_child_model_refs
                        else 0
                    ),
                )

            control_settings = ControlSettingsService(
                settings_store,
                control_plane_plan.model_options,
                control_plane_plan.name_catalog,
                settings_preflight=child_budget_preflight,
            )
            credential_store = CredentialStore(control_plane_plan.config_dir)
            credential_store.initialize()
        except Exception:
            resolved_provider_host._stop_for_kernel(self)
            resolved_provider_host._revoke_unpublished_kernel_start(self)
            raise
        self._provider_runtime_host = resolved_provider_host
        self._provider_runtime_plan = provider_runtime_plan
        self._provider_runtime = provider_runtime
        # Main and Child work share one physical executor so max_active_jobs,
        # per-channel capacity, and queue pressure are one root-wide fact.
        self._child_runtime = provider_runtime
        self.credential_store = credential_store
        self.control_settings = control_settings
        self._standard_port_authority = resolved_standard_port_authority
        self._standard_task_resolution_hints = _StandardTaskResolutionHints()
        self.consultation_policies = control_plane_plan.consultation_policies
        self._consultation_delivery_registration: (
            EffectStartAuthorityRegistration | None
        ) = None
        self._provider_binding: ProviderRuntimeBinding | None = None
        self._proposal_projector: CanonicalProviderProposalProjector | None = None
        self._web_root: object | None = None
        self._web_runtime_plan = resolved_web_plan
        self._managed_tool_backends = MappingProxyType(
            supplied_tool_backends
        )
        self._managed_tool_authorities = MappingProxyType(
            supplied_tool_authorities
        )
        self._managed_tool_descriptors = MappingProxyType(
            dict(runnable_non_web)
        )
        self._tool_gateways: dict[str, UnifiedToolExecutionGateway] = {}
        self._tool_gateway_descriptor_refs: dict[str, tuple[str, ...]] = {}
        self._tool_gateway_catalogs: dict[
            str, _IssuedTaskToolGatewayCatalog
        ] = {}
        self._web_runtimes: dict[str, WebRuntimeComposition] = {}
        self._web_gateways: dict[str, UnifiedToolExecutionGateway] = {}
        self._web_services: dict[
            str,
            tuple[WebSearchService, WebOpenService],
        ] = {}
        self._web_staged_execution_id: str | None = None
        self._web_staged_runtime: WebRuntimeComposition | None = None
        self._web_staging_thread_id: int | None = None
        self._management_lock = threading.RLock()
        self._stop_lock = threading.Lock()
        self._startup_lock = threading.Lock()
        self._startup_completed = None
        self._startup_failure = None
        self._application_condition = threading.Condition(threading.Lock())
        self._application_operation_local = threading.local()
        self._application_operation_count = 0
        self._application_admission_open = True
        self._retirement_capability: _KernelTerminalRetirementCapability | None = None
        self._live_epoch_request: _LiveRuntimeEpochRequest | None = None
        self._b12_authorities: dict[
            str, _KernelB12FinalizationAuthority
        ] = {}
        self._child_runtime_binding: object | None = None
        self._child_runtime_issuer: _KernelChildRuntimeIssuer | None = None
        self._child_scheduler_port: _KernelB05ChildSchedulerPort | None = None
        self._child_runtime_staging: dict[str, object] = {}
        self._child_allocation_authority: _KernelChildAllocationAuthority | None = None
        self._child_main_authority: KernelMainChildExecutionAuthority | None = None
        self._finalization_resolver: _KernelFinalizationResolver | None = None
        self._startup_coordinator: B04StartupRecoveryCoordinator | None = None
        self._task_driver: _TaskRuntimeDriver | None = None
        self._tool_barrier: ToolFinalizationObligationPort | None = None
        self._tool_verifier_ports: B03TaskRoutedToolVerifierPorts | None = None
        self._component_identities: tuple[object, ...] = ()
        self._pending_provider_routes = provider_routes
        self._pending_provider_policy = provider_policy or ProviderRuntimePolicy()
        try:
            self._standard_port_authority._bind_kernel(self)
        except StandardPortAuthorityConfigurationError as error:
            self._provider_runtime_host._stop_for_kernel(self)
            self._provider_runtime_host._revoke_unpublished_kernel_start(self)
            raise KernelConflictError(
                "production kernel standard-port authority binding failed"
            ) from error

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise KernelConflictError("production kernel is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("production kernel cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("production kernel cannot be copied")

    def __reduce__(self):
        raise TypeError("production kernel cannot be serialized")

    def _activation_is_open(self) -> bool:
        return bool(
            self._phase == _KERNEL_PHASE_ACTIVATING
            and not self._sealed
            and _kernel_is_issued(self)
        )

    @contextmanager
    def _application_operation_scope(self):
        """Linearize every published non-stop call against admission closure."""

        local = self._application_operation_local
        if getattr(local, "active", False):
            raise KernelConflictError("nested application operation is forbidden")
        with self._application_condition:
            if (
                self._phase != _KERNEL_PHASE_ACTIVE
                or not self._application_admission_open
            ):
                raise KernelDormantError("production application admission is closed")
            object.__setattr__(
                self,
                "_application_operation_count",
                self._application_operation_count + 1,
            )
        local.active = True
        try:
            self._assert_integrity()
            yield
        finally:
            local.active = False
            with self._application_condition:
                next_count = self._application_operation_count - 1
                if next_count < 0:
                    object.__setattr__(self, "_application_operation_count", 0)
                    raise KernelConflictError(
                        "application operation ownership underflowed"
                    )
                object.__setattr__(
                    self,
                    "_application_operation_count",
                    next_count,
                )
                self._application_condition.notify_all()

    def _activate(self) -> None:
        if (
            self._sealed
            or self._phase != _KERNEL_PHASE_CONSTRUCTED
            or not _kernel_is_issued(self)
        ):
            raise KernelConflictError("production kernel activation is invalid")
        object.__setattr__(self, "_phase", _KERNEL_PHASE_ACTIVATING)
        self.composition._bind_unique_kernel(self)
        self._live_epoch_request = self.task_store._arm_kernel_live_epoch(self)
        self._tool_verifier_ports = B03TaskRoutedToolVerifierPorts(
            store=self.task_store,
            lifecycle_reader=self.composition.lifecycle,
        )
        self.composition._bind_kernel_tool_verifier_ports(
            self,
            self._tool_verifier_ports,
        )
        self._child_runtime_issuer = _KernelChildRuntimeIssuer(self)
        self._child_allocation_authority = _KernelChildAllocationAuthority(self)
        self._child_main_authority = KernelMainChildExecutionAuthority(self)
        from .child_runtime import _compose_child_runtime_binding_for_kernel

        _compose_child_runtime_binding_for_kernel(
            kernel=self,
            runtime=self._child_runtime,
            provider_routes=self._pending_provider_routes,
        )
        provider_authority = B05ProviderDispatchAuthority(
            reader=self.composition.lifecycle,
            codec=self.composition.b05_codec,
            data_root=self.task_store.data_root,
        )
        self._provider_binding = _issue_production_provider_runtime_binding(
            kernel=self,
            task_store=self.task_store,
            runtime=self._provider_runtime,
            route_registrations=self._pending_provider_routes,
            authority=provider_authority,
            effect_queue=self.effect_queue,
            credential_authority=self.credential_store,
            policy=self._pending_provider_policy,
            projector_registry=self.composition.projector_registry,
            wall_clock_ms=None,
            monotonic=None,
            sleep=None,
            fault_injector=None,
        )
        provider_executor = self._provider_binding.require_executor()
        if provider_executor._budget_governor() is not self.composition.budget_governor:
            raise KernelDormantError(
                "provider runtime did not bind the root B06 accounting authority"
            )
        self.composition.context_authority._bind_compaction_provider(
            provider_executor
        )
        child_binding = self._child_runtime_binding
        raw_child_port = getattr(
            getattr(child_binding, "_runtime_port", None),
            "_raw_port",
            None,
        )
        if raw_child_port is None:
            raise KernelDormantError("Child runtime raw ingress is missing")
        tool_registration = self.composition.lifecycle._effect_start_authorities.get(
            B05_TOOL_EFFECT_AUTHORITY_REF
        )
        tool_intent_verifier = getattr(tool_registration, "intent_verifier", None)
        if not callable(getattr(tool_intent_verifier, "bind_child_intent_reader", None)):
            raise KernelDormantError("B04 tool authority cannot bind B08 intents")
        tool_intent_verifier.bind_child_intent_reader(raw_child_port)
        self._child_runtime_staging["tool_intent_verifier"] = tool_intent_verifier
        from .tool_runtime import KernelChildToolExecutionPort

        child_tool_executor = KernelChildToolExecutionPort(
            kernel=self,
            child_intent_reader=raw_child_port,
        )
        raw_child_port._bind_child_tool_executor(child_tool_executor)
        self._child_runtime_staging["tool_executor"] = child_tool_executor
        raw_child_port._bind_shared_runtime_ingress()
        self._proposal_projector = _issue_canonical_provider_proposal_projector(
            proof_port=self._provider_binding.require_executor(),
            decoder=None,
            production=True,
            kernel=self,
        )
        self._child_scheduler_port = _KernelB05ChildSchedulerPort(self)
        self._finalization_resolver = _KernelFinalizationResolver(self)
        lifecycle = self.composition.lifecycle
        if "tool" in lifecycle._barrier_evidence_verifiers:
            raise KernelConflictError(
                "tool finalization barrier authority is already owned"
            )
        self._tool_barrier = ToolFinalizationObligationPort(
            task_store=self.task_store,
            lifecycle=lifecycle,
        )
        lifecycle._barrier_evidence_verifiers["tool"] = self._tool_barrier
        if (
            CONSULTATION_DELIVERY_AUTHORITY_REF
            in self.composition.lifecycle._effect_start_authorities
        ):
            raise KernelConflictError(
                "consultation delivery effect authority is already owned"
            )
        consultation_verifier = ConsultationDeliveryIntentVerifier(
            codec=self.composition.b05_codec
        )
        self._consultation_delivery_registration = EffectStartAuthorityRegistration(
            authority_ref=CONSULTATION_DELIVERY_AUTHORITY_REF,
            kind="consultation_delivery",
            intent_verifier=consultation_verifier,
            sink=self.effect_queue,
            domain_event_types=consultation_verifier.domain_event_types,
        )
        self.composition.lifecycle._effect_start_authorities[
            CONSULTATION_DELIVERY_AUTHORITY_REF
        ] = self._consultation_delivery_registration
        self._web_root = _create_web_runtime_production_root(
            kernel=self,
            credential_store=self.credential_store,
            control_settings=self.control_settings,
        )
        self._startup_coordinator = B04StartupRecoveryCoordinator(
            final_store=self.final_store,
            task_store=self.task_store,
            admission=self.composition.admission,
            scheduler=self.scheduler,
            lease_manager=self.composition.lease_manager,
            finalization_resolver=self._finalization_resolver,
        )
        self._task_driver = _TaskRuntimeDriver(self)
        self._component_identities = (
            self.composition,
            self.task_store,
            self.composition.lifecycle,
            self.composition.admission,
            self.composition.lease_manager,
            self.scheduler,
            self.final_store,
            self.effect_queue,
            self._provider_runtime_host,
            self._provider_runtime_plan,
            self._provider_runtime,
            self.credential_store,
            self.control_settings,
            self._standard_port_authority,
            self._standard_task_resolution_hints,
            self.consultation_policies,
            self._consultation_delivery_registration,
            self._provider_binding,
            self._proposal_projector,
            self._web_root,
            self._web_runtime_plan,
            self._management_lock,
            self._stop_lock,
            self._startup_lock,
            self._application_condition,
            self._application_operation_local,
            self._live_epoch_request,
            self._child_runtime,
            self._child_runtime_binding,
            self._child_runtime_issuer,
            self._child_scheduler_port,
            self._child_allocation_authority,
            self._child_main_authority,
            self._finalization_resolver,
            self._startup_coordinator,
            self._task_driver,
            self._tool_barrier,
            self._tool_verifier_ports,
        )
        rollback_staging = dict(self._child_runtime_staging)
        self._child_runtime_staging.clear()
        object.__setattr__(self, "_phase", _KERNEL_PHASE_ACTIVE)
        object.__setattr__(self, "_sealed", True)
        try:
            self._validate_assembly(
                expected_phase=_KERNEL_PHASE_ACTIVE,
                require_runtime_running=True,
            )
        except Exception:
            object.__setattr__(self, "_sealed", False)
            object.__setattr__(self, "_phase", _KERNEL_PHASE_ACTIVATING)
            self._child_runtime_staging.update(rollback_staging)
            raise
        del self._pending_provider_routes
        del self._pending_provider_policy

    def _rollback_activation(self) -> None:
        """Compensate every authority claimed before activation publication."""

        if not self._activation_is_open():
            raise KernelConflictError("production kernel rollback is invalid")
        try:
            for search_service, _open_service in tuple(self._web_services.values()):
                search_service.close()

            from .child_runtime import (
                _rollback_child_runtime_composition_for_kernel,
            )

            # Child and provider share one physical runtime.  The narrower
            # Child claim must retire first; otherwise provider release cannot
            # prove that it is the last owner.
            _rollback_child_runtime_composition_for_kernel(self)

            provider_binding = self._provider_binding
            if provider_binding is not None:
                provider_executor = provider_binding.require_executor()
                provider_executor._stop_runtime_for_kernel(self)
                if (
                    self.composition.context_authority._compaction_provider
                    is provider_executor
                ):
                    self.composition.context_authority._unbind_compaction_provider(
                        provider_executor
                    )
            _revoke_production_provider_runtime_activation(
                kernel=self,
                runtime=self._provider_runtime,
                binding=provider_binding,
            )
            self._provider_runtime_host._stop_for_kernel(self)

            _revoke_canonical_provider_projectors_for_kernel(self)
            _revoke_web_runtime_production_roots_for_kernel(self)
            if self.composition._kernel_binding is not None:
                self.composition._rollback_unique_kernel(self)
        except Exception as error:
            object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)
            raise KernelConflictError(
                "production kernel activation compensation was incomplete"
            ) from error

        self._web_runtimes.clear()
        self._web_gateways.clear()
        self._tool_gateways.clear()
        self._tool_gateway_descriptor_refs.clear()
        self._tool_gateway_catalogs.clear()
        self._web_services.clear()
        self._b12_authorities.clear()
        object.__setattr__(self, "_provider_binding", None)
        object.__setattr__(self, "_proposal_projector", None)
        registration = self._consultation_delivery_registration
        if (
            registration is not None
            and self.composition.lifecycle._effect_start_authorities.get(
                CONSULTATION_DELIVERY_AUTHORITY_REF
            )
            is registration
        ):
            self.composition.lifecycle._effect_start_authorities.pop(
                CONSULTATION_DELIVERY_AUTHORITY_REF,
                None,
            )
        object.__setattr__(self, "_consultation_delivery_registration", None)
        object.__setattr__(self, "_web_root", None)
        object.__setattr__(self, "_child_runtime_issuer", None)
        object.__setattr__(self, "_child_scheduler_port", None)
        self._child_runtime_staging.clear()
        object.__setattr__(self, "_child_allocation_authority", None)
        object.__setattr__(self, "_child_main_authority", None)
        object.__setattr__(self, "_finalization_resolver", None)
        object.__setattr__(self, "_startup_coordinator", None)
        object.__setattr__(self, "_task_driver", None)
        if (
            self._tool_barrier is not None
            and self.composition.lifecycle._barrier_evidence_verifiers.get(
                "tool"
            )
            is self._tool_barrier
        ):
            self.composition.lifecycle._barrier_evidence_verifiers.pop(
                "tool",
                None,
            )
        object.__setattr__(self, "_tool_barrier", None)
        object.__setattr__(self, "_tool_verifier_ports", None)
        object.__setattr__(self, "_component_identities", ())

        live_epoch_request = self._live_epoch_request
        try:
            if type(live_epoch_request) is _LiveRuntimeEpochRequest:
                if self.task_store._kernel_live_epoch_is_owned(
                    self,
                    live_epoch_request,
                ):
                    close_outcome = self.task_store._close_kernel_live_epoch(
                        self,
                        live_epoch_request,
                    )
                    if close_outcome is not _LiveRuntimeEpochCloseOutcome.CLOSED:
                        raise KernelConflictError(
                            "activation rollback received a foreign epoch close outcome"
                        )
                elif self.task_store._kernel_live_epoch_is_armed(
                    self,
                    live_epoch_request,
                ):
                    self.task_store._disarm_kernel_live_epoch(
                        self,
                        live_epoch_request,
                    )
                else:
                    raise KernelConflictError(
                        "activation rollback lost its live epoch authority"
                    )
        except Exception as error:
            object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)
            raise KernelConflictError(
                "production kernel activation compensation was incomplete"
            ) from error
        object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)

    def _assert_integrity(self) -> None:
        self._assert_phase_integrity(
            expected_phase=_KERNEL_PHASE_ACTIVE,
            require_runtime_running=True,
        )

    def _assert_stopping_integrity(self) -> None:
        self._assert_phase_integrity(
            expected_phase=_KERNEL_PHASE_STOPPING,
            require_runtime_running=False,
        )

    def _assert_stopped_integrity(self) -> None:
        self._assert_phase_integrity(
            expected_phase=_KERNEL_PHASE_STOPPED,
            require_runtime_running=False,
            require_live_epoch_armed=False,
        )

    def _assert_phase_integrity(
        self,
        *,
        expected_phase: str,
        require_runtime_running: bool,
        require_live_epoch_armed: bool = True,
    ) -> None:
        """Check live ownership and lifecycle, not the immutable assembled graph."""
        with self._application_condition:
            admission_open = self._application_admission_open
            operation_count = self._application_operation_count
        epoch_armed = self.task_store._kernel_live_epoch_is_armed(
            self, self._live_epoch_request
        )
        if (
            not self._sealed
            or self._phase != expected_phase
            or not _kernel_is_issued(self)
            or not self.composition.production_ready
            or type(admission_open) is not bool
            or type(operation_count) is not int
            or operation_count < 0
            or (
                expected_phase != _KERNEL_PHASE_ACTIVE
                and (admission_open or operation_count != 0)
            )
            or epoch_armed != require_live_epoch_armed
            or (
                not require_live_epoch_armed
                and self.task_store._kernel_live_epoch_is_owned(
                    self, self._live_epoch_request
                )
            )
            or not self._child_runtime_binding._active
            or (
                require_runtime_running
                and self._provider_runtime.health().get("running") is not True
            )
        ):
            raise KernelDormantError(
                "production kernel ownership or lifecycle is no longer active"
            )

    def _validate_assembly(
        self,
        *,
        expected_phase: str,
        require_runtime_running: bool,
        require_live_epoch_armed: bool = True,
    ) -> None:
        with self._application_condition:
            application_admission_open = self._application_admission_open
            application_operation_count = self._application_operation_count
        managed_name_catalog = self.composition.admission.name_catalog
        child_binding = self._child_runtime_binding
        child_controller = getattr(child_binding, "_controller", None)
        child_verifier = getattr(child_binding, "_domain_verifier", None)
        child_binding_verifier = getattr(
            child_binding,
            "_production_binding_is_exact",
            None,
        )
        child_binding_is_exact = bool(
            callable(child_binding_verifier)
            and child_binding_verifier(
                require_runtime_running=require_runtime_running,
            )
        )
        raw_child_port = getattr(
            getattr(child_binding, "_runtime_port", None),
            "_raw_port",
            None,
        )
        expected = (
            self.composition,
            self.task_store,
            self.composition.lifecycle,
            self.composition.admission,
            self.composition.lease_manager,
            self.scheduler,
            self.final_store,
            self.effect_queue,
            self._provider_runtime_host,
            self._provider_runtime_plan,
            self._provider_runtime,
            self.credential_store,
            self.control_settings,
            self._standard_port_authority,
            self._standard_task_resolution_hints,
            self.consultation_policies,
            self._consultation_delivery_registration,
            self._provider_binding,
            self._proposal_projector,
            self._web_root,
            self._web_runtime_plan,
            self._management_lock,
            self._stop_lock,
            self._startup_lock,
            self._application_condition,
            self._application_operation_local,
            self._live_epoch_request,
            self._child_runtime,
            self._child_runtime_binding,
            self._child_runtime_issuer,
            self._child_scheduler_port,
            self._child_allocation_authority,
            self._child_main_authority,
            self._finalization_resolver,
            self._startup_coordinator,
            self._task_driver,
            self._tool_barrier,
            self._tool_verifier_ports,
        )
        if (
            not self._sealed
            or self._phase != expected_phase
            or type(application_admission_open) is not bool
            or type(application_operation_count) is not int
            or application_operation_count < 0
            or (
                expected_phase != _KERNEL_PHASE_ACTIVE
                and (
                    application_admission_open
                    or application_operation_count != 0
                )
            )
            or not _kernel_is_issued(self)
            or len(expected) != len(self._component_identities)
            or any(
                current is not frozen
                for current, frozen in zip(
                    expected,
                    self._component_identities,
                    strict=True,
                )
            )
            or not _composition_kernel_binding_is_exact(
                self.composition._kernel_binding,
                self.composition,
                self,
            )
            or not self.composition.production_ready
            or type(self._live_epoch_request) is not _LiveRuntimeEpochRequest
            or (
                require_live_epoch_armed
                and not self.task_store._kernel_live_epoch_is_armed(
                    self,
                    self._live_epoch_request,
                )
            )
            or (
                not require_live_epoch_armed
                and (
                    self.task_store._kernel_live_epoch_is_armed(
                        self,
                        self._live_epoch_request,
                    )
                    or self.task_store._kernel_live_epoch_is_owned(
                        self,
                        self._live_epoch_request,
                    )
                )
            )
            or self.control_settings._name_catalog is not managed_name_catalog
            or type(self._standard_port_authority)
            is not StandardPortAuthorityRegistry
            or not self._standard_port_authority.is_exact_for(self)
            or type(self._standard_task_resolution_hints)
            is not _StandardTaskResolutionHints
            or getattr(child_binding, "_name_catalog", None)
            is not managed_name_catalog
            or getattr(child_controller, "name_catalog", None)
            is not managed_name_catalog
            or getattr(child_verifier, "name_catalog", None)
            is not managed_name_catalog
            or getattr(child_binding, "_identity_allocator", None)
            is not self.composition.admission.identity_allocator
            or getattr(child_controller, "identity_allocator", None)
            is not self.composition.admission.identity_allocator
            or getattr(child_verifier, "identity_allocator", None)
            is not self.composition.admission.identity_allocator
            or type(self._provider_runtime_host) is not ProviderRuntimeHost
            or type(self._provider_runtime_plan) is not KernelProviderRuntimePlan
            or not self._provider_runtime_host._is_exact_for(
                self,
                data_root=self.task_store.data_root,
                resource_root=self._provider_runtime_plan.resource_root,
                model_asset_root=self._provider_runtime_plan.model_asset_root,
                runtime_config=self._provider_runtime_plan.runtime_config,
                channels_config=self._provider_runtime_plan.channels_config,
            )
            or self._provider_runtime_host._runtime is not self._provider_runtime
            or not _v2_owned_runtime_provider_factory_is_exact(
                self._provider_runtime,
                self,
                getattr(self._provider_binding, "provider_executor", None),
                self._provider_runtime_host._provider_factory,
            )
            or self.composition.context_authority._compaction_provider
            is not getattr(self._provider_binding, "provider_executor", None)
            or not _provider_runtime_binding_is_production(self._provider_binding)
            or type(self._child_allocation_authority)
            is not _KernelChildAllocationAuthority
            or type(self._child_scheduler_port)
            is not _KernelB05ChildSchedulerPort
            or type(self._child_runtime_issuer) is not _KernelChildRuntimeIssuer
            or type(self._child_main_authority)
            is not KernelMainChildExecutionAuthority
            or self._child_runtime_binding is None
            or not child_binding_is_exact
            or getattr(self._child_runtime, "_v2_child_runtime_owner", None)
            is None
            or self._provider_runtime._v2_provider_kernel_owner is not self
            or self._child_runtime is not self._provider_runtime
            or not _v2_owned_runtime_owner_is_exact(
                self._child_runtime,
                self,
                raw_child_port,
                "child",
            )
            or type(self._tool_verifier_ports)
            is not B03TaskRoutedToolVerifierPorts
            or type(self._tool_barrier) is not ToolFinalizationObligationPort
            or self.composition.lifecycle._barrier_evidence_verifiers.get(
                "tool"
            )
            is not self._tool_barrier
            or type(self._consultation_delivery_registration)
            is not EffectStartAuthorityRegistration
            or self.composition.lifecycle._effect_start_authorities.get(
                CONSULTATION_DELIVERY_AUTHORITY_REF
            )
            is not self._consultation_delivery_registration
            or type(self._web_runtime_plan) is not KernelWebRuntimePlan
            or not self._managed_tool_catalog_is_exact()
            or set(self._web_runtimes) != set(self._web_gateways)
            or set(self._web_runtimes) != set(self._b12_authorities)
            or set(self._web_runtimes) != set(self._web_services)
            or not set(self._web_gateways) <= set(self._tool_gateways)
            or set(self._tool_gateways)
            != set(self._tool_gateway_descriptor_refs)
            or set(self._tool_gateways) != set(self._tool_gateway_catalogs)
            or any(
                type(self._tool_gateway_catalogs.get(execution_id))
                is not _IssuedTaskToolGatewayCatalog
                or not self._tool_gateway_catalogs[execution_id].is_active_for(
                    owner_lock=self._management_lock,
                    execution_id=execution_id,
                    descriptor_refs=self._tool_gateway_descriptor_refs[
                        execution_id
                    ],
                    gateway=gateway,
                )
                for execution_id, gateway in self._tool_gateways.items()
            )
            or any(
                self._tool_gateways.get(execution_id) is not gateway
                for execution_id, gateway in self._web_gateways.items()
            )
            or self._child_runtime_staging
            or any(
                type(services[0]) is not WebSearchService
                or type(services[1]) is not WebOpenService
                for services in self._web_services.values()
            )
            or self._startup_coordinator.finalization_resolver
            is not self._finalization_resolver
            or type(self._task_driver) is not _TaskRuntimeDriver
            or self._task_driver._kernel is not self
        ):
            raise KernelDormantError(
                "production kernel component identity changed or is incomplete"
            )

    def stop_provider_runtime(self) -> None:
        """Advance the one-way ACTIVE -> STOPPING -> STOPPED lifecycle."""

        if getattr(self._application_operation_local, "active", False):
            raise KernelConflictError(
                "kernel stop cannot wait on its own application operation"
            )
        with self._stop_lock:
            with self._application_condition:
                if self._phase == _KERNEL_PHASE_STOPPED:
                    return
                if self._phase == _KERNEL_PHASE_ACTIVE:
                    object.__setattr__(
                        self,
                        "_application_admission_open",
                        False,
                    )
                elif self._phase != _KERNEL_PHASE_STOPPING:
                    raise KernelDormantError(
                        "kernel cannot stop from its current phase"
                    )

            driver = self._task_driver
            if type(driver) is not _TaskRuntimeDriver:
                raise KernelDormantError("Task runtime driver is not composed")

            if self._phase == _KERNEL_PHASE_ACTIVE:
                with self._application_condition:
                    while self._application_operation_count:
                        self._application_condition.wait()
                self._assert_integrity()
                with self._application_condition:
                    if (
                        self._phase != _KERNEL_PHASE_ACTIVE
                        or self._application_admission_open
                        or self._application_operation_count != 0
                    ):
                        raise KernelDormantError(
                            "application admission changed during stop drain"
                        )
                    object.__setattr__(self, "_phase", _KERNEL_PHASE_STOPPING)
            self._assert_stopping_integrity()
            driver.record_shutdown_stage("kernel.request-stop", outcome="started")
            try:
                driver.request_stop()
            except BaseException:
                driver.record_shutdown_stage("kernel.request-stop", outcome="failed")
                raise
            driver.record_shutdown_stage("kernel.request-stop", outcome="completed")

            with self._management_lock:
                search_services = tuple(
                    services[0] for services in self._web_services.values()
                )
            for search_service in search_services:
                search_service.close()
            binding = self._provider_binding
            if binding is None:
                raise KernelDormantError("provider runtime was not activated")
            executor = binding.require_executor()
            driver.record_shutdown_stage(
                "kernel.provider-executor-stop", outcome="started"
            )
            try:
                executor._stop_runtime_for_kernel(self)
            except BaseException:
                driver.record_shutdown_stage(
                    "kernel.provider-executor-stop", outcome="failed"
                )
                raise
            driver.record_shutdown_stage(
                "kernel.provider-executor-stop", outcome="completed"
            )
            driver.record_shutdown_stage(
                "kernel.provider-host-stop", outcome="started"
            )
            try:
                self._provider_runtime_host._stop_for_kernel(self)
            except BaseException:
                driver.record_shutdown_stage(
                    "kernel.provider-host-stop", outcome="failed"
                )
                raise
            driver.record_shutdown_stage(
                "kernel.provider-host-stop", outcome="completed"
            )
            driver.record_shutdown_stage("kernel.driver-join", outcome="started")
            try:
                driver.join()
            except BaseException:
                driver.record_shutdown_stage("kernel.driver-join", outcome="failed")
                raise
            if self._provider_runtime.health().get("running") is not False:
                raise KernelDormantError("provider runtime did not stop")
            self._assert_stopping_integrity()

            live_epoch_request = self._live_epoch_request
            if type(live_epoch_request) is not _LiveRuntimeEpochRequest:
                raise KernelDormantError("kernel live epoch owner is missing")
            if self.task_store._kernel_live_epoch_is_owned(
                self,
                live_epoch_request,
            ):
                try:
                    close_outcome = self.task_store._close_kernel_live_epoch(
                        self,
                        live_epoch_request,
                    )
                except _LiveRuntimeEpochCloseError as error:
                    if (
                        error.outcome
                        is _LiveRuntimeEpochCloseOutcome.RETRYABLE_PRECHECK_FAILURE
                    ):
                        raise KernelConflictError(
                            "kernel live epoch close retained its authority"
                        ) from error
                    with self._application_condition:
                        object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)
                    raise KernelDormantError(
                        "kernel live epoch release became uncertain; root is poisoned"
                    ) from error
                if close_outcome is not _LiveRuntimeEpochCloseOutcome.CLOSED:
                    with self._application_condition:
                        object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)
                    raise KernelDormantError(
                        "kernel live epoch close returned a foreign outcome"
                    )
            elif self.task_store._kernel_live_epoch_is_armed(
                self,
                live_epoch_request,
            ):
                self.task_store._disarm_kernel_live_epoch(
                    self,
                    live_epoch_request,
                )
            else:
                raise KernelDormantError("kernel live epoch ownership was lost")
            with self._application_condition:
                object.__setattr__(self, "_phase", _KERNEL_PHASE_STOPPED)

    def _validate_terminal_retirement_capability(
        self,
        capability: object,
        *,
        component: str,
    ) -> None:
        allowed_components = {
            "runtime",
            "child",
            "provider",
            "provider_host",
            "web",
            "composition",
            "standard_port_authority",
            "kernel_broker",
        }
        with self._application_condition:
            if (
                component not in allowed_components
                or type(capability) is not _KernelTerminalRetirementCapability
                or self._retirement_capability is not capability
                or capability.kernel_ref() is not self
                or capability.thread_id != threading.get_ident()
                or self._phase != _KERNEL_PHASE_RETIRING
                or self._application_admission_open
                or self._application_operation_count != 0
                or not _kernel_is_issued(self)
            ):
                raise KernelConflictError(
                    "kernel terminal retirement capability is invalid"
                )

    def _retirement_execution_cleanup_is_complete(
        self,
        capability: object,
        *,
        execution_id: str,
    ) -> bool:
        self._validate_terminal_retirement_capability(
            capability,
            component="web",
        )
        return bool(execution_id in capability.completed_execution_ids)

    def _terminal_retirement_execution_snapshot(self) -> tuple[str, ...]:
        """Prove durable and in-memory zero before issuing terminal authority."""

        self._assert_stopped_integrity()
        live_execution_ids = self.task_store.list_live_execution_ids()
        final_candidates = self.final_store.list_final_candidates()
        final_records = self.final_store.list_records()
        completed_execution_ids = tuple(
            sorted(record.task_execution_id for record in final_records)
        )
        if (
            live_execution_ids
            or final_candidates
            or len(set(completed_execution_ids)) != len(completed_execution_ids)
        ):
            raise KernelConflictError(
                "kernel terminal retirement requires durable execution zero"
            )
        for record in final_records:
            continuation = self.final_store.load_cleanup_continuation(record)
            if (
                continuation.state is not CleanupContinuationState.COMPLETED
                or continuation.pending_target_refs
            ):
                raise KernelConflictError(
                    "kernel terminal retirement requires completed FinalLedger cleanup"
                )
        scheduler_snapshot = self.scheduler.snapshot()
        if (
            scheduler_snapshot.queued_execution_ids
            or scheduler_snapshot.active_execution_ids
            or scheduler_snapshot.closing_execution_ids
            or self.effect_queue.list_enqueued()
        ):
            raise KernelConflictError(
                "kernel terminal retirement found queued or leased work"
            )
        driver = self._task_driver
        if type(driver) is not _TaskRuntimeDriver:
            raise KernelConflictError(
                "kernel terminal retirement lost its Task driver"
            )
        with driver._lock:
            if (
                not driver._stop_requested.is_set()
                or driver._coordinator is not None
                or driver._workers
                or driver._waiting_consultations
            ):
                raise KernelConflictError(
                    "kernel terminal retirement found active Task runtime work"
                )
        main_child_authority = self._child_main_authority
        if type(main_child_authority) is not KernelMainChildExecutionAuthority:
            raise KernelConflictError(
                "kernel terminal retirement lost its Child authority"
            )
        with main_child_authority._lock:
            if main_child_authority._inflight_requests:
                raise KernelConflictError(
                    "kernel terminal retirement found active Child authority"
                )
        completed = set(completed_execution_ids)
        with self._management_lock:
            owned_execution_ids = (
                set(self._tool_gateways)
                | set(self._tool_gateway_descriptor_refs)
                | set(self._tool_gateway_catalogs)
                | set(self._web_runtimes)
                | set(self._web_gateways)
                | set(self._web_services)
                | set(self._b12_authorities)
            )
            if (
                not owned_execution_ids <= completed
                or self._web_staged_execution_id is not None
                or self._web_staged_runtime is not None
                or self._web_staging_thread_id is not None
                or self._child_runtime_staging
            ):
                raise KernelConflictError(
                    "kernel terminal retirement found an unclosed runtime graph"
                )
        if (
            self.task_store.list_live_execution_ids() != live_execution_ids
            or self.final_store.list_final_candidates() != final_candidates
            or self.effect_queue.list_enqueued()
        ):
            raise KernelConflictError(
                "kernel terminal retirement durable zero changed during preflight"
            )
        return completed_execution_ids

    def _retire_child_runtime_binding(
        self,
        binding: object,
        *,
        issuer: object,
        retirement_capability: object,
    ) -> None:
        """Sever kernel-local B08 retainers after the shared runtime claim is gone."""

        self._validate_terminal_retirement_capability(
            retirement_capability,
            component="child",
        )
        from .child_runtime import ChildRuntimeBinding

        adapter = getattr(binding, "_runtime_port", None)
        raw_runtime_port = getattr(adapter, "_raw_port", None)
        main_authority = self._child_main_authority
        allocation_authority = self._child_allocation_authority
        if (
            type(binding) is not ChildRuntimeBinding
            or self._child_runtime_binding is not binding
            or self._child_runtime_issuer is not issuer
            or getattr(binding, "_kernel_issuer", None) is not issuer
            or type(adapter) is not KernelChildProviderExecutionAdapter
            or adapter._binding is not binding
            or getattr(raw_runtime_port, "_runtime_ingress_bound", None) is not False
            or getattr(self._child_runtime, "_v2_child_runtime_owner", None)
            is not None
            or not _v2_owned_runtime_is_unclaimed(self._child_runtime)
            or type(main_authority) is not KernelMainChildExecutionAuthority
            or type(allocation_authority) is not _KernelChildAllocationAuthority
        ):
            raise KernelConflictError(
                "Child terminal retirement binding is foreign or incomplete"
            )
        with main_authority._lock:
            if main_authority._inflight_requests:
                raise KernelConflictError(
                    "Child terminal retirement found an active authorization"
                )
            object.__setattr__(main_authority, "_raw_issuer", None)
        with allocation_authority._lock:
            allocation_authority._issued.clear()
        with adapter._lock:
            adapter._proofs.clear()
            adapter._launch_aborts.clear()
            object.__setattr__(adapter, "_binding", None)
        with issuer._lock:
            object.__setattr__(issuer, "_adapter_issued", False)
            object.__setattr__(issuer, "_claimed", False)
        object.__setattr__(self, "_child_runtime_binding", None)
        object.__setattr__(self, "_child_runtime_issuer", None)
        object.__setattr__(self, "_child_scheduler_port", None)
        object.__setattr__(self, "_child_allocation_authority", None)
        object.__setattr__(self, "_child_main_authority", None)

    def retire(self) -> None:
        """Permanently retire a stopped, fully cleaned unique kernel."""

        if getattr(self._application_operation_local, "active", False):
            raise KernelConflictError(
                "kernel retire cannot run inside an application operation"
            )
        with self._stop_lock:
            with self._application_condition:
                if self._phase == _KERNEL_PHASE_RETIRED:
                    return
                if self._phase != _KERNEL_PHASE_STOPPED:
                    raise KernelDormantError(
                        "kernel must be stopped before terminal retirement"
                    )
            completed_execution_ids = (
                self._terminal_retirement_execution_snapshot()
            )
            with self._application_condition:
                if self._phase != _KERNEL_PHASE_STOPPED:
                    raise KernelDormantError(
                        "kernel phase changed during terminal preflight"
                    )
                object.__setattr__(self, "_phase", _KERNEL_PHASE_RETIRING)
            capability: _KernelTerminalRetirementCapability | None = None
            try:
                capability = _issue_kernel_terminal_retirement_capability(
                    self,
                    completed_execution_ids=completed_execution_ids,
                )
                object.__setattr__(self, "_retirement_capability", capability)
                self._preflight_terminal_retirement_components(capability)
            except Exception:
                object.__setattr__(self, "_retirement_capability", None)
                with self._application_condition:
                    object.__setattr__(self, "_phase", _KERNEL_PHASE_STOPPED)
                raise

            try:
                self._retire_terminal_components(capability)
            except Exception as error:
                with self._application_condition:
                    object.__setattr__(self, "_phase", _KERNEL_PHASE_FAILED)
                raise KernelDormantError(
                    "kernel terminal retirement became incomplete; root is poisoned"
                ) from error
            object.__setattr__(self, "_retirement_capability", None)
            with self._application_condition:
                object.__setattr__(self, "_phase", _KERNEL_PHASE_RETIRED)

    def _preflight_terminal_retirement_components(
        self,
        capability: _KernelTerminalRetirementCapability,
    ) -> None:
        from .child_runtime import (
            _preflight_child_runtime_retirement_for_kernel,
        )

        provider_binding = self._provider_binding
        child_binding = self._child_runtime_binding
        provider_executor = getattr(provider_binding, "provider_executor", None)
        child_executor = getattr(
            getattr(child_binding, "_runtime_port", None),
            "_raw_port",
            None,
        )
        _preflight_kernel_terminal_retirement(self, capability)
        self._provider_runtime._preflight_v2_execution_retirement(
            self,
            provider_executor,
            child_executor,
            _retirement_capability=capability,
        )
        _preflight_child_runtime_retirement_for_kernel(
            self,
            retirement_capability=capability,
        )
        _preflight_production_provider_runtime_retirement(
            kernel=self,
            runtime=self._provider_runtime,
            binding=provider_binding,
            retirement_capability=capability,
        )
        self._provider_runtime_host._preflight_terminal_retirement(
            self,
            capability,
        )
        _preflight_canonical_provider_projector_terminal_retirement(
            self,
            self._proposal_projector,
            retirement_capability=capability,
        )
        with self._management_lock:
            web_runtimes = tuple(sorted(self._web_runtimes.items()))
        for _execution_id, runtime in web_runtimes:
            runtime._authority._preflight_published_kernel_runtime_retirement(
                kernel=self,
                composition=runtime,
                retirement_capability=capability,
            )
        _preflight_web_runtime_production_root_retirement_for_kernel(
            kernel=self,
            root=self._web_root,
            retirement_capability=capability,
            expected_execution_ids=tuple(
                execution_id for execution_id, _runtime in web_runtimes
            ),
        )
        self.composition._preflight_terminal_retirement(
            self,
            retirement_capability=capability,
            expect_child_retired=False,
        )
        self._standard_port_authority._preflight_terminal_retirement(
            self,
            retirement_capability=capability,
        )

    def _retire_terminal_components(
        self,
        capability: _KernelTerminalRetirementCapability,
    ) -> None:
        from .child_runtime import (
            _retire_child_runtime_composition_for_kernel,
        )

        provider_binding = self._provider_binding
        child_binding = self._child_runtime_binding
        provider_executor = provider_binding.provider_executor
        child_executor = child_binding._runtime_port._raw_port
        self._provider_runtime._retire_v2_execution(
            self,
            provider_executor,
            child_executor,
            _retirement_capability=capability,
        )
        _retire_child_runtime_composition_for_kernel(
            self,
            retirement_capability=capability,
        )
        _retire_production_provider_runtime_for_kernel(
            kernel=self,
            runtime=self._provider_runtime,
            binding=provider_binding,
            retirement_capability=capability,
        )
        _retire_canonical_provider_projector_for_kernel(
            self,
            self._proposal_projector,
            retirement_capability=capability,
        )
        self._provider_runtime_host._retire_terminal_kernel(self, capability)
        with self._management_lock:
            web_runtimes = tuple(sorted(self._web_runtimes.items()))
        for _execution_id, runtime in web_runtimes:
            runtime._authority._retire_published_kernel_runtime(
                kernel=self,
                composition=runtime,
                retirement_capability=capability,
            )
        _retire_web_runtime_production_root_for_kernel(
            kernel=self,
            root=self._web_root,
            retirement_capability=capability,
        )
        with self._management_lock:
            self._web_runtimes.clear()
            self._web_gateways.clear()
            self._web_services.clear()
            self._b12_authorities.clear()
            self._tool_gateways.clear()
            self._tool_gateway_descriptor_refs.clear()
            self._tool_gateway_catalogs.clear()
        registration = self._consultation_delivery_registration
        if (
            self.composition.lifecycle._effect_start_authorities.get(
                CONSULTATION_DELIVERY_AUTHORITY_REF
            )
            is not registration
        ):
            raise KernelConflictError(
                "consultation authority changed during terminal retirement"
            )
        self.composition.lifecycle._effect_start_authorities.pop(
            CONSULTATION_DELIVERY_AUTHORITY_REF
        )
        if (
            self.composition.lifecycle._barrier_evidence_verifiers.get("tool")
            is not self._tool_barrier
        ):
            raise KernelConflictError(
                "finalization barrier changed during terminal retirement"
            )
        self.composition.lifecycle._barrier_evidence_verifiers.pop("tool")
        driver = self._task_driver
        with driver._lock:
            driver._blocked_heads.clear()
            driver._failures.clear()
        self.composition.context_authority._unbind_compaction_provider(
            provider_executor
        )
        self.composition._retire_terminal_kernel(
            self,
            retirement_capability=capability,
        )
        self._standard_port_authority._retire_terminal_kernel(
            self,
            retirement_capability=capability,
        )
        object.__setattr__(self, "_provider_binding", None)
        object.__setattr__(self, "_proposal_projector", None)
        object.__setattr__(self, "_web_root", None)
        object.__setattr__(self, "_consultation_delivery_registration", None)
        object.__setattr__(self, "_finalization_resolver", None)
        object.__setattr__(self, "_startup_coordinator", None)
        object.__setattr__(self, "_task_driver", None)
        object.__setattr__(self, "_tool_barrier", None)
        object.__setattr__(self, "_tool_verifier_ports", None)
        object.__setattr__(self, "_component_identities", ())
        _retire_kernel_issuer_claims(self, capability)

    def managed_child_policy(
        self,
        *,
        execution_id: str,
    ) -> KernelManagedChildPolicy:
        """Join frozen Task authority with the current next-acquisition slot limit."""

        self._assert_integrity()
        materialization = self.composition.resolve_execution_materialization(
            execution_id
        )
        admission = materialization.admission
        task_settings = admission.task_settings_snapshot
        route = materialization.route
        if (
            materialization.execution_id != execution_id
            or admission.execution_id != execution_id
            or materialization.admission_task_settings_sha256
            != task_settings.snapshot_sha256
            or route.admission_task_settings_sha256
            != task_settings.snapshot_sha256
        ):
            raise KernelConflictError(
                "Child policy does not share the Task admission materialization"
            )
        snapshot = self.control_settings.snapshot()
        settings = snapshot.settings
        if type(settings) is not WorkbenchV2Settings:
            raise KernelDormantError("managed settings snapshot is foreign")
        slots = settings.child_slots_per_main
        managed_slots = slots if task_settings.allowed_child_model_refs else 0
        try:
            validate_child_enabled_budget_policy(
                materialization.budget_policy,
                child_slots_per_main=managed_slots,
            )
        except B06ConflictError as error:
            raise KernelConflictError(
                "managed Child slots exceed the sealed root budget authority"
            ) from error
        values = {
            "schema_version": "1.0",
            "execution_id": execution_id,
            "task_port_ref": admission.request.task_port_ref,
            "admission_task_settings_sha256": task_settings.snapshot_sha256,
            "admission_settings_revision": task_settings.settings_revision,
            "allowed_model_refs": task_settings.allowed_child_model_refs,
            "child_model_selection_policy": (
                task_settings.child_model_selection_policy
            ),
            "parent_capabilities": tuple(
                sorted(set(route.capability.allowed_tool_refs))
            ),
            "child_slots_per_main": slots,
            "delegation_enabled": bool(
                slots > 0 and task_settings.allowed_child_model_refs
            ),
            "acquisition_settings_revision": settings.revision,
        }
        return KernelManagedChildPolicy(
            **values,
            policy_sha256=canonical_sha256(
                {
                    key: (
                        list(value)
                        if isinstance(value, tuple)
                        else value.value
                        if isinstance(value, ChildModelSelectionPolicy)
                        else value
                    )
                    for key, value in values.items()
                }
            ),
        )

    def prove_child_allocation(
        self,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> CanonicalChildAllocationProof:
        self._assert_integrity()
        authority = self._child_allocation_authority
        assert authority is not None
        return authority.issue(request, authorization)

    def verify_child_allocation_proof(
        self,
        proof: CanonicalChildAllocationProof,
        *,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
    ) -> bool:
        self._assert_integrity()
        authority = self._child_allocation_authority
        return bool(
            authority is not None
            and authority.verify(
                proof,
                request=request,
                authorization=authorization,
            )
        )

    @property
    def child_main_execution_authority(self) -> KernelMainChildExecutionAuthority:
        self._assert_integrity()
        authority = self._child_main_authority
        if authority is None or authority._raw_issuer is None:
            raise KernelDormantError(
                "B08 Main Child execution authority is not attached"
            )
        return authority

    @property
    def system_release_ready(self) -> bool:
        """G1/G2/G3 release readiness is deliberately not asserted here."""

        return False

    def _tool_limit_resolver(
        self,
        execution_id: str,
        descriptor: UnifiedToolDescriptor,
    ) -> tuple[BudgetPolicySnapshot, ToolAttemptReservationProfile]:
        self._assert_integrity()
        policy = self.composition.resolve_execution_materialization(
            execution_id
        ).budget_policy
        profile = policy.tool_attempt_profile(descriptor.descriptor_ref)
        if profile is None:
            raise KernelDormantError(
                "Task-frozen Tool Attempt reservation profile is unavailable"
            )
        return policy, profile

    def _owns_tool_limit_resolver(self, resolver: object) -> bool:
        return bool(
            getattr(resolver, "__self__", None) is self
            and getattr(resolver, "__func__", None)
            is WorkbenchV2ProductionKernel._tool_limit_resolver
        )

    def _build_managed_web_services(
        self,
    ) -> tuple[WebSearchService, WebOpenService]:
        plan = self._web_runtime_plan
        cache = getattr(self.composition, "shared_channel_cache", None)
        shared = None if cache is None else cache.web
        if plan.availability is not ToolAvailabilityState.AVAILABLE:
            raise KernelDormantError("managed web tools are dormant")
        api_key = ""
        if shared is None and plan.search_backend is WebSearchBackend.DEEPSEEK_API:
            if not plan.credential_present or plan.credential_ref is None:
                raise KernelDormantError(
                    "managed web search credential is unavailable"
                )
            try:
                api_key = self.credential_store.resolve_for_provider(
                    plan.credential_ref,
                    expected_generation=plan.credential_generation,
                ).get_secret_value()
            except CredentialNotConfigured as error:
                raise KernelDormantError(
                    "managed web search credential is unavailable"
                ) from error
        settings = shared.service_settings() if shared is not None else WebSearchSettingsConfig(
            backend=plan.search_backend,
            api_key=api_key,
            default_limit=plan.default_limit,
            default_region=plan.default_region,
            default_safesearch=plan.default_safesearch,
            default_time_range=plan.default_time_range,
            request_timeout_seconds=plan.request_timeout_seconds,
        )
        search_service = (
            WebSearchService(settings) if shared is None
            else WebSearchService(settings, shared_search_configuration=shared)
        )
        try:
            open_service = WebOpenService(
                transport=StdlibPinnedWebTransport(),
                resolver=ManagedSystemDnsResolver(),
                readers=ManagedBuiltinWebReader(),
                robots_policy=ManagedRobotsPolicy(),
                supervisor=ManagedProcessWebSupervisor(),
            )
            if not open_service.production_ready:
                raise KernelDormantError(
                    "kernel-built web.open recipe is not process-bounded"
                )
            return search_service, open_service
        except Exception:
            search_service.close()
            raise

    def _read_managed_web_plan_fact(
        self,
        execution_id: str,
    ) -> tuple[_KernelWebRuntimePlanFact | None, int, int, bool, bool]:
        transactions = self.task_store.read_transactions(execution_id)
        facts: list[_KernelWebRuntimePlanFact] = []
        has_writer = False
        has_tool_attempt = False
        for transaction in transactions:
            for event in transaction.events:
                if event.event_type in {
                    WEB_ATTEMPT_WRITER_AUTHORITY_EVENT,
                    WEB_ATTEMPT_SNAPSHOT_EVENT,
                }:
                    has_writer = True
                if event.event_type == TOOL_ATTEMPT_SNAPSHOT_EVENT:
                    has_tool_attempt = True
                if event.event_type != _KERNEL_WEB_RUNTIME_PLAN_EVENT:
                    continue
                try:
                    fact = _KernelWebRuntimePlanFact.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                except (TypeError, ValueError) as error:
                    raise KernelDormantError(
                        "durable web runtime plan fact is not canonical"
                    ) from error
                if (
                    event.task_execution_id != execution_id
                    or fact.execution_id != execution_id
                    or event.artifact_refs
                ):
                    raise KernelDormantError(
                        "durable web runtime plan belongs to another Task"
                    )
                facts.append(fact)
        if len(facts) > 1:
            raise KernelDormantError("Task has multiple durable web runtime plans")
        head = transactions[-1]
        return (
            facts[0] if facts else None,
            head.sequence,
            head.generation,
            has_writer,
            has_tool_attempt,
        )

    def _managed_web_registry_binding(
        self,
    ) -> tuple[str, tuple[tuple[str, str], ...]]:
        snapshot = self.composition.tool_registry.management_snapshot
        descriptors = tuple(
            sorted(
                (
                    (item.descriptor_ref, item.descriptor_sha256)
                    for item in snapshot.descriptors
                    if item.descriptor_ref
                    in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
                ),
            )
        )
        if len(descriptors) != 2:
            raise KernelDormantError(
                "managed B07 registry lacks the exact B12 descriptor pair"
            )
        return snapshot.registry_sha256, descriptors

    def _assert_managed_web_plan_fact(
        self,
        fact: _KernelWebRuntimePlanFact,
    ) -> None:
        registry_sha256, descriptors = self._managed_web_registry_binding()
        if (
            fact.plan != self._web_runtime_plan
            or fact.management_registry_sha256 != registry_sha256
            or fact.descriptor_sha256_by_ref != descriptors
        ):
            raise KernelConflictError(
                "durable web runtime plan differs from the managed B07/B12 graph"
            )

    def _persist_managed_web_plan(self, execution_id: str) -> None:
        expected_plan = self._web_runtime_plan
        for _attempt in range(16):
            fact, sequence, generation, has_writer, _has_tool_attempt = (
                self._read_managed_web_plan_fact(execution_id)
            )
            if fact is not None:
                self._assert_managed_web_plan_fact(fact)
                return
            if has_writer:
                raise KernelDormantError(
                    "legacy B12 writer lacks its durable managed runtime plan"
                )
            registry_sha256, descriptors = self._managed_web_registry_binding()
            fact = _KernelWebRuntimePlanFact.create(
                execution_id=execution_id,
                plan=expected_plan,
                management_registry_sha256=registry_sha256,
                descriptor_sha256_by_ref=descriptors,
            )
            occurred_at = self.composition.lease_manager._wall_clock()
            event = LedgerEvent.create(
                event_id=f"b12-web-runtime-plan-{fact.fact_sha256}",
                event_type=_KERNEL_WEB_RUNTIME_PLAN_EVENT,
                payload=fact.model_dump(mode="json"),
                task_execution_id=execution_id,
                occurred_at_unix_ms=occurred_at,
                artifact_refs=(),
            )
            try:
                self.task_store.commit(
                    execution_id,
                    (event,),
                    expected_sequence=sequence,
                    expected_generation=generation,
                    idempotency_key=f"b12-web-runtime-plan-{canonical_sha256([execution_id, fact.plan_sha256])}",
                    committed_at_unix_ms=occurred_at,
                )
            except (LedgerConflictError, IdempotencyConflictError):
                continue
        raise KernelConflictError("durable web runtime plan CAS retries exhausted")

    def _validate_task_tool_envelope(
        self,
        *,
        execution_id: str,
        envelope: TaskToolEnvelope,
    ) -> tuple[str, ...]:
        snapshot = self.composition.tool_registry.management_snapshot
        registered = {
            item.descriptor_ref: item for item in snapshot.descriptors
        }
        type_valid = type(envelope) is TaskToolEnvelope
        execution_matches = bool(
            type_valid and envelope.execution_id == execution_id
        )
        registry_matches = bool(
            type_valid
            and envelope.management_registry_sha256 == snapshot.registry_sha256
        )
        descriptors = envelope.descriptors if type_valid else ()
        descriptor_matches = sum(
            registered.get(item.descriptor_ref) == item for item in descriptors
        )
        descriptor_missing = sum(
            item.descriptor_ref not in registered for item in descriptors
        )
        descriptor_mismatch = len(descriptors) - descriptor_matches - descriptor_missing
        health_only_mismatch = 0
        health_checked_at_only_mismatch = 0
        descriptor_non_health_mismatch = 0
        for durable in descriptors:
            current = registered.get(durable.descriptor_ref)
            if current is None or current == durable:
                continue
            durable_static = durable.model_dump(
                mode="json", exclude={"health", "descriptor_sha256"}
            )
            current_static = current.model_dump(
                mode="json", exclude={"health", "descriptor_sha256"}
            )
            if durable_static != current_static:
                descriptor_non_health_mismatch += 1
                continue
            health_only_mismatch += 1
            durable_health = durable.health.model_dump(
                mode="json", exclude={"checked_at_unix_ms", "health_sha256"}
            )
            current_health = current.health.model_dump(
                mode="json", exclude={"checked_at_unix_ms", "health_sha256"}
            )
            if durable_health == current_health:
                health_checked_at_only_mismatch += 1
        if not (
            type_valid
            and execution_matches
            and registry_matches
            and descriptor_matches == len(descriptors)
        ):
            error = KernelDormantError(
                "Task tool envelope does not match the sealed management catalog"
            )
            if not type_valid:
                reason = "envelope-type-mismatch"
            elif not execution_matches:
                reason = "execution-id-mismatch"
            elif not registry_matches:
                reason = "registry-digest-mismatch"
            elif descriptor_missing:
                reason = "descriptor-missing"
            else:
                reason = "descriptor-mismatch"
            attach_recovery_envelope_diagnostic(
                error,
                {
                    "stage": "catalog-compare",
                    "reason": reason,
                    "failing_execution_alias": canonical_sha256(execution_id)[:16],
                    "envelope_parse_valid": True,
                    "envelope_type_valid": type_valid,
                    "execution_id_matches": execution_matches,
                    "management_registry_sha256_matches": registry_matches,
                    "descriptor_count": len(descriptors),
                    "descriptor_match_count": descriptor_matches,
                    "descriptor_missing_count": descriptor_missing,
                    "descriptor_mismatch_count": descriptor_mismatch,
                    "current_catalog_descriptor_count": len(registered),
                    "health_only_mismatch_count": health_only_mismatch,
                    "health_checked_at_only_mismatch_count": (
                        health_checked_at_only_mismatch
                    ),
                    "descriptor_non_health_mismatch_count": (
                        descriptor_non_health_mismatch
                    ),
                    "registry_hash_only_unattributed": bool(
                        type_valid
                        and execution_matches
                        and not registry_matches
                        and descriptor_missing == 0
                        and descriptor_mismatch == 0
                    ),
                    "durable_registry_sha256_prefix": (
                        envelope.management_registry_sha256[:16]
                        if type_valid
                        else None
                    ),
                    "current_registry_sha256_prefix": snapshot.registry_sha256[:16],
                },
            )
            raise error
        return envelope.descriptor_refs

    def _managed_non_web_selection(
        self,
        descriptor_refs: tuple[str, ...],
    ) -> tuple[dict[str, ToolExecutionBackend], dict[str, object]]:
        if not self._managed_tool_catalog_is_exact():
            raise KernelDormantError(
                "managed non-web backend identity catalog changed"
            )
        web_refs = {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        selected_refs = tuple(ref for ref in descriptor_refs if ref not in web_refs)
        backends = {
            ref: self._managed_tool_backends[ref]
            for ref in selected_refs
            if ref in self._managed_tool_backends
        }
        if set(backends) != set(selected_refs):
            raise KernelDormantError(
                "frozen Task descriptor lacks its managed execution backend"
            )
        descriptors = self._managed_tool_descriptors
        authority_refs = {
            descriptors[ref].origin.execution_authority_ref
            for ref in selected_refs
        }
        authorities = {
            ref: authority
            for ref, authority in self._managed_tool_authorities.items()
            if ref in authority_refs
        }
        if set(authorities) != authority_refs:
            raise KernelDormantError(
                "frozen Task backend lacks its exact identity authority"
            )
        return backends, authorities

    def _managed_tool_catalog_is_exact(self) -> bool:
        descriptors = self._managed_tool_descriptors
        authority_refs = {
            item.origin.execution_authority_ref
            for item in descriptors.values()
        }
        if (
            set(self._managed_tool_backends) != set(descriptors)
            or set(self._managed_tool_authorities) != authority_refs
        ):
            return False
        for descriptor_ref, descriptor in descriptors.items():
            backend = self._managed_tool_backends[descriptor_ref]
            authority = self._managed_tool_authorities[
                descriptor.origin.execution_authority_ref
            ]
            if (
                getattr(backend, "descriptor_ref", None) != descriptor_ref
                or any(
                    not callable(getattr(backend, operation, None))
                    for operation in ("query", "execute", "reconcile")
                )
                or getattr(authority, "authority_ref", None)
                != descriptor.origin.execution_authority_ref
                or not _managed_backend_identity_is_exact(
                    descriptor=descriptor,
                    backend=backend,
                    authority=authority,
                )
            ):
                return False
        return True

    def _new_tool_gateway(
        self,
        *,
        execution_id: str,
        backends: Mapping[str, ToolExecutionBackend],
        authorities: Mapping[str, object],
    ) -> UnifiedToolExecutionGateway:
        from .tool_runtime import KernelToolArtifactCommitter

        artifact_service = ArtifactIngressService(
            artifact_store=self.task_store,
            projector_registry=self.composition.projector_registry,
        )
        ledger = B03DurableToolAttemptLedger(
            store=self.task_store,
            execution_id=execution_id,
        )
        child_intent_reader = getattr(
            getattr(getattr(self, "_child_runtime_binding", None), "_runtime_port", None),
            "_raw_port",
            None,
        )
        gateway = UnifiedToolExecutionGateway(
            ledger=ledger,
            budget_authority=B06ToolBudgetAuthority(
                governor=self.composition.budget_governor,
                view_reader=self.composition.lifecycle.read_lifecycle_view,
                limit_resolver=self._tool_limit_resolver,
                clock=self.composition.lease_manager._wall_clock,
            ),
            result_projector=create_web_result_projector(artifact_service),
            backends=backends,
            effect_start_verifier=B04ToolEffectStartVerifier(
                self.composition.lifecycle,
                child_intent_reader,
                b05_codec=self.composition.b05_codec,
            ),
            execution_context_factory=TaskToolExecutionContextFactory(
                lifecycle_reader=self.composition.lifecycle,
                materializer=self.task_store,
                wall_clock_high_water=self.composition.lease_manager,
                artifact_commit_port=KernelToolArtifactCommitter(
                    task_store=self.task_store,
                    lifecycle=self.composition.lifecycle,
                    budget_governor=self.composition.budget_governor,
                    attempt_ledger=ledger,
                    child_intent_reader=child_intent_reader,
                    b05_codec=self.composition.b05_codec,
                ),
            ),
            wall_clock_high_water=self.composition.lease_manager,
            backend_identity_authorities=authorities,
            clock=self.composition.lease_manager._wall_clock,
        )
        gateway._backends = MappingProxyType(dict(gateway._backends))
        gateway._backend_identity_authorities = MappingProxyType(
            dict(gateway._backend_identity_authorities)
        )
        return gateway

    def _accept_task_tool_gateway_catalog(
        self,
        *,
        execution_id: str,
        gateway: UnifiedToolExecutionGateway,
        descriptor_refs: tuple[str, ...],
        expected_backends: Mapping[str, ToolExecutionBackend],
        expected_authorities: Mapping[str, object],
    ) -> _IssuedTaskToolGatewayCatalog:
        """Perform the full immutable catalog check once, before publication."""

        if (
            type(gateway) is not UnifiedToolExecutionGateway
            or set(gateway._backends) != set(descriptor_refs)
            or set(gateway._backends) != set(expected_backends)
            or any(
                gateway._backends.get(ref) is not backend
                for ref, backend in expected_backends.items()
            )
            or set(gateway._backend_identity_authorities)
            != set(expected_authorities)
            or any(
                gateway._backend_identity_authorities.get(ref) is not authority
                for ref, authority in expected_authorities.items()
            )
        ):
            raise KernelDormantError(
                "Task gateway backend catalog was added to, removed from, or replaced"
            )
        return _IssuedTaskToolGatewayCatalog(
            owner_lock=self._management_lock,
            execution_id=execution_id,
            descriptor_refs=descriptor_refs,
            gateway=gateway,
            _issuer=_TOOL_GATEWAY_CATALOG_ISSUER,
        )

    def _assert_task_tool_gateway_catalog(
        self,
        *,
        execution_id: str,
        gateway: UnifiedToolExecutionGateway,
        descriptor_refs: tuple[str, ...],
    ) -> None:
        accepted = self._tool_gateway_catalogs.get(execution_id)
        if (
            type(accepted) is not _IssuedTaskToolGatewayCatalog
            or not accepted.is_active_for(
                owner_lock=self._management_lock,
                execution_id=execution_id,
                descriptor_refs=descriptor_refs,
                gateway=gateway,
            )
        ):
            raise KernelDormantError(
                "Task gateway backend catalog was added to, removed from, or replaced"
            )

    def compose_tool_runtime(
        self,
        *,
        execution_id: str,
        envelope: TaskToolEnvelope,
    ) -> UnifiedToolExecutionGateway:
        """Publish one exact B09 gateway from a frozen per-Task catalog."""

        self._assert_integrity()
        descriptor_refs = self._validate_task_tool_envelope(
            execution_id=execution_id,
            envelope=envelope,
        )
        if not descriptor_refs:
            raise KernelDormantError("Task tool envelope is empty")
        with self._management_lock:
            existing = self._tool_gateways.get(execution_id)
            existing_refs = self._tool_gateway_descriptor_refs.get(execution_id)
        if existing is not None:
            if existing_refs != descriptor_refs:
                raise KernelConflictError("Task B09 gateway differs from its frozen catalog")
            self._assert_task_tool_gateway_catalog(
                execution_id=execution_id,
                gateway=existing,
                descriptor_refs=existing_refs,
            )
            return existing
        web_refs = {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
        selected_web = set(descriptor_refs) & web_refs
        if selected_web:
            if selected_web != web_refs:
                raise KernelDormantError("Task selected only half of the web pair")
            self.compose_web_runtime(
                execution_id=execution_id,
                envelope=envelope,
            )
            return self.tool_gateway(execution_id)
        with self._management_lock:
            if execution_id in self._tool_gateways:
                raise KernelConflictError("Task already owns a B09 gateway")
            backends, authorities = self._managed_non_web_selection(
                descriptor_refs
            )
            gateway = self._new_tool_gateway(
                execution_id=execution_id,
                backends=backends,
                authorities=authorities,
            )
            accepted_catalog = self._accept_task_tool_gateway_catalog(
                execution_id=execution_id,
                gateway=gateway,
                descriptor_refs=descriptor_refs,
                expected_backends=backends,
                expected_authorities=authorities,
            )
            self._tool_gateways[execution_id] = gateway
            self._tool_gateway_descriptor_refs[execution_id] = descriptor_refs
            self._tool_gateway_catalogs[execution_id] = accepted_catalog
            try:
                self._assert_task_tool_gateway_catalog(
                    execution_id=execution_id,
                    gateway=gateway,
                    descriptor_refs=descriptor_refs,
                )
            except Exception:
                self._tool_gateways.pop(execution_id, None)
                self._tool_gateway_descriptor_refs.pop(execution_id, None)
                self._tool_gateway_catalogs.pop(execution_id, None)
                raise
            return gateway

    def compose_web_runtime(
        self,
        *,
        execution_id: str,
        envelope: TaskToolEnvelope | None = None,
    ) -> WebRuntimeComposition:
        self._assert_integrity()
        if not execution_id:
            raise KernelConflictError("web runtime execution ID is invalid")
        descriptor_refs = (
            tuple(sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF)))
            if envelope is None
            else self._validate_task_tool_envelope(
                execution_id=execution_id,
                envelope=envelope,
            )
        )
        if not {
            WEB_SEARCH_DESCRIPTOR_REF,
            WEB_OPEN_DESCRIPTOR_REF,
        } <= set(descriptor_refs):
            raise KernelDormantError("web runtime requires the complete web pair")
        with self._management_lock:
            if (
                execution_id in self._web_runtimes
                or execution_id in self._tool_gateways
                or self._web_staged_execution_id is not None
            ):
                raise KernelConflictError("Task already owns a web runtime")
            object.__setattr__(self, "_web_staged_execution_id", execution_id)
            object.__setattr__(
                self,
                "_web_staging_thread_id",
                threading.get_ident(),
            )
            try:
                self._persist_managed_web_plan(execution_id)
                search_service, open_service = self._build_managed_web_services()
                runtime = _create_managed_web_runtime_composition_for_kernel(
                    kernel=self,
                    management_root=self._web_root,
                    execution_id=execution_id,
                    search_service=search_service,
                    open_service=open_service,
                )
                object.__setattr__(self, "_web_staged_runtime", runtime)
                descriptors = create_web_tool_descriptors(
                    runtime_composition=runtime
                )
                production_descriptors = {
                    item.descriptor_ref: item
                    for item in (
                        self.composition.tool_registry.management_snapshot.descriptors
                    )
                    if item.descriptor_ref
                    in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
                }
                if (
                    set(production_descriptors)
                    != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
                    or any(
                        production_descriptors[item.descriptor_ref] != item
                        for item in descriptors
                    )
                ):
                    raise KernelDormantError(
                        "B12 runtime descriptors are not the exact B07 management registry pair"
                    )
                backends, authorities = self._managed_non_web_selection(
                    descriptor_refs
                )
                backends.update(
                    {
                        WEB_SEARCH_DESCRIPTOR_REF: runtime.search_backend,
                        WEB_OPEN_DESCRIPTOR_REF: runtime.open_backend,
                    }
                )
                authorities["workbench.web.execution"] = (
                    runtime._backend_identity_authority_for_kernel(self)
                )
                gateway = self._new_tool_gateway(
                    execution_id=execution_id,
                    backends=backends,
                    authorities=authorities,
                )
                accepted_catalog = self._accept_task_tool_gateway_catalog(
                    execution_id=execution_id,
                    gateway=gateway,
                    descriptor_refs=descriptor_refs,
                    expected_backends=backends,
                    expected_authorities=authorities,
                )
                concrete_authority = (
                    runtime._finalization_authority_for_kernel(self)
                )
                finalization_authority = _KernelB12FinalizationAuthority(
                    kernel=self,
                    execution_id=execution_id,
                    authority=concrete_authority,
                )
                if runtime._authority._verify_gateway_graph(
                    gateway=gateway,
                    binding=runtime._authority._binding(runtime),
                    dispatch_capability=gateway._web_dispatch_capability,
                ) is not True:
                    raise KernelDormantError(
                        "B12 gateway changed before atomic publication"
                    )
                self._web_root._publish_runtime(
                    kernel=self,
                    execution_id=execution_id,
                    runtime=runtime,
                )
                # These publications are observed only under this lock;
                # no production-owned partial runtime is ever externally true.
                self._web_runtimes[execution_id] = runtime
                self._web_gateways[execution_id] = gateway
                self._tool_gateways[execution_id] = gateway
                self._tool_gateway_descriptor_refs[execution_id] = descriptor_refs
                self._tool_gateway_catalogs[execution_id] = accepted_catalog
                self._b12_authorities[execution_id] = finalization_authority
                self._web_services[execution_id] = (
                    search_service,
                    open_service,
                )
                self._assert_task_tool_gateway_catalog(
                    execution_id=execution_id,
                    gateway=gateway,
                    descriptor_refs=descriptor_refs,
                )
                return runtime
            except Exception:
                self._web_runtimes.pop(execution_id, None)
                self._web_gateways.pop(execution_id, None)
                self._tool_gateways.pop(execution_id, None)
                self._tool_gateway_descriptor_refs.pop(execution_id, None)
                self._tool_gateway_catalogs.pop(execution_id, None)
                self._b12_authorities.pop(execution_id, None)
                self._web_services.pop(execution_id, None)
                cleanup_errors: list[Exception] = []
                staged = self._web_staged_runtime
                if type(staged) is WebRuntimeComposition:
                    try:
                        staged._authority._revoke_unpublished_kernel_runtime(
                            kernel=self,
                            composition=staged,
                        )
                    except Exception as cleanup_error:
                        cleanup_errors.append(cleanup_error)
                try:
                    self._web_root._abort_unpublished_runtime(
                        kernel=self,
                        execution_id=execution_id,
                    )
                except Exception as cleanup_error:
                    cleanup_errors.append(cleanup_error)
                staged_search = locals().get("search_service")
                if type(staged_search) is WebSearchService:
                    try:
                        staged_search.close()
                    except Exception as cleanup_error:
                        cleanup_errors.append(cleanup_error)
                if cleanup_errors:
                    raise KernelDormantError(
                        "web runtime compose compensation did not close cleanly"
                    ) from cleanup_errors[0]
                raise
            finally:
                object.__setattr__(self, "_web_staged_runtime", None)
                object.__setattr__(self, "_web_staged_execution_id", None)
                object.__setattr__(self, "_web_staging_thread_id", None)

    def web_gateway(self, execution_id: str) -> UnifiedToolExecutionGateway:
        gateway = self.tool_gateway(execution_id)
        with self._management_lock:
            web_gateway = self._web_gateways.get(execution_id)
        if web_gateway is not gateway:
            raise KernelDormantError("Task has no kernel-owned B09 gateway")
        return gateway

    def tool_gateway(self, execution_id: str) -> UnifiedToolExecutionGateway:
        self._assert_integrity()
        with self._management_lock:
            gateway = self._tool_gateways.get(execution_id)
            descriptor_refs = self._tool_gateway_descriptor_refs.get(execution_id)
            if (
                type(gateway) is not UnifiedToolExecutionGateway
                or descriptor_refs is None
            ):
                raise KernelDormantError("Task has no kernel-owned B09 gateway")
            self._assert_task_tool_gateway_catalog(
                execution_id=execution_id,
                gateway=gateway,
                descriptor_refs=descriptor_refs,
            )
            return gateway

    def _owns_web_gateway(
        self,
        gateway: object,
        runtime: WebRuntimeComposition,
    ) -> bool:
        execution_id = getattr(runtime.repository, "execution_id", None)
        with self._management_lock:
            return bool(
                _kernel_is_issued(self)
                and self._web_runtimes.get(execution_id) is runtime
                and self._web_gateways.get(execution_id) is gateway
                and self._b12_authorities.get(execution_id) is not None
            )

    def finalization_controller(self, execution_id: str) -> FinalizationController:
        self._assert_integrity()
        with self._management_lock:
            authority = self._b12_authorities.get(execution_id)
        return FinalizationController(
            lifecycle=self.composition.lifecycle,
            final_store=self.final_store,
            identity_allocator=self.composition.admission.identity_allocator,
            b12_authority=authority,
            provider_failure_resolver=(
                self._provider_binding.require_executor()
                if self._provider_binding is not None
                else None
            ),
        )

    def _attach_child_runtime_binding(
        self,
        binding: object,
        *,
        issuer: _KernelChildRuntimeIssuer,
    ) -> None:
        if self._sealed:
            self._assert_integrity()
        elif not self._activation_is_open():
            raise KernelDormantError("B08 attach is outside kernel activation")
        from .child_runtime import ChildRuntimeBinding

        with self._management_lock:
            runtime_port = getattr(binding, "_runtime_port", None)
            if (
                issuer is not self._child_runtime_issuer
                or type(binding) is not ChildRuntimeBinding
                or not binding.production_composed
                or binding._task_store is not self.task_store
                or binding._lifecycle is not self.composition.lifecycle
                or getattr(binding, "_kernel_issuer", None) is not issuer
                or type(runtime_port) is not KernelChildProviderExecutionAdapter
                or runtime_port._kernel is not self
                or runtime_port._binding is not None
                or binding._controller.runtime_port is not runtime_port
                or binding._main_spawn_issuer is None
                or binding._time_authority is not self._child_main_authority
                or self._child_runtime_binding is not None
            ):
                raise KernelConflictError(
                    "B08 child runtime binding is foreign or already owned"
                )
            authority = self._child_main_authority
            if type(authority) is not KernelMainChildExecutionAuthority:
                raise KernelDormantError("Main Child execution authority is missing")
            raw_issuer = binding._main_spawn_issuer
            authority._bind_raw_issuer(raw_issuer)
            try:
                runtime_port._activate(binding)
                object.__setattr__(self, "_child_runtime_binding", binding)
            except Exception:
                if runtime_port._binding is binding:
                    runtime_port._rollback_activation(binding)
                authority._rollback_raw_issuer(raw_issuer)
                raise

    def _durable_open_tool_envelope(
        self,
        execution_id: str,
    ) -> TaskToolEnvelope | None:
        state = self.composition.b05_codec.read_fold(
            self.composition.lifecycle,
            execution_id,
        )
        prepared = open_prepared_steps(state)
        if not prepared:
            return None
        if len(prepared) != 1:
            error = KernelDormantError(
                "startup found more than one durable open Step"
            )
            attach_recovery_envelope_diagnostic(
                error,
                {
                    "stage": "open-step-scan",
                    "reason": "open-step-count-invalid",
                    "failing_execution_alias": canonical_sha256(execution_id)[:16],
                    "open_prepared_step_count": len(prepared),
                    "envelope_parse_valid": None,
                    "envelope_type_valid": None,
                    "execution_id_matches": None,
                    "management_registry_sha256_matches": None,
                },
            )
            raise error
        authority = prepared[0].projection_request.tool_authority
        if authority is None:
            return None
        try:
            if authority.schema_version == "2.0":
                catalog = authority.task_catalog_ref
                disclosure_ref = authority.step_disclosure_ref
                if catalog is None or disclosure_ref is None:
                    raise ValueError("referenced tool authority is incomplete")
                def accept_catalog() -> _AcceptedTaskToolCatalog:
                    return _AcceptedTaskToolCatalog(
                        self.composition.tool_registry.accept_referenced_task_envelope(
                            catalog,
                            self.task_store.read_artifact(
                                execution_id,
                                catalog.catalog_artifact,
                            ),
                        ),
                        catalog.catalog_artifact,
                    )

                cached = getattr(self.task_store, "_cached_live_value", None)
                if not callable(cached):
                    accepted_catalog = accept_catalog()
                else:
                    catalog_cell = cached(
                        execution_id,
                        "tool-authority.task-envelope.v2",
                        "current",
                        _AcceptedTaskToolCatalogCell,
                        immutable=True,
                    )
                    if type(catalog_cell) is not _AcceptedTaskToolCatalogCell:
                        raise ValueError("Task tool catalog cache is foreign")
                    accepted_catalog = catalog_cell.resolve(
                        key=task_tool_catalog_cache_key(catalog),
                        artifact=catalog.catalog_artifact,
                        builder=accept_catalog,
                    )
                envelope = accepted_catalog.envelope
                disclosure = (
                    self.composition.tool_registry.accept_referenced_step_disclosure(
                        envelope=envelope,
                        reference=disclosure_ref,
                    )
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
        except (TypeError, ValueError, ToolEnvelopeViolation) as error:
            dormant = KernelDormantError(
                "startup found a corrupt durable Task tool envelope"
            )
            attach_recovery_envelope_diagnostic(
                dormant,
                {
                    "stage": "envelope-parse",
                    "reason": "envelope-parse-invalid",
                    "failing_execution_alias": canonical_sha256(execution_id)[:16],
                    "open_prepared_step_count": 1,
                    "envelope_parse_valid": False,
                    "envelope_type_valid": None,
                    "execution_id_matches": None,
                    "management_registry_sha256_matches": None,
                },
            )
            raise dormant from error
        try:
            self._validate_task_tool_envelope(
                execution_id=execution_id,
                envelope=envelope,
            )
        except KernelDormantError as error:
            existing = recovery_envelope_diagnostic(error) or {}
            attach_recovery_envelope_diagnostic(
                error,
                {**existing, "open_prepared_step_count": 1},
            )
            raise
        return envelope

    def _restore_durable_tool_runtime_graphs(
        self,
        execution_ids: tuple[str, ...],
    ) -> None:
        """Reopen exact B09/B12 graphs before the official B04 recovery fence."""

        for ordinal, execution_id in enumerate(execution_ids, start=1):
            with self._management_lock:
                if execution_id in self._tool_gateways:
                    continue
            try:
                envelope = self._durable_open_tool_envelope(execution_id)
            except KernelDormantError as error:
                existing = recovery_envelope_diagnostic(error) or {}
                attach_recovery_envelope_diagnostic(
                    error,
                    {
                        **existing,
                        "live_execution_count": len(execution_ids),
                        "execution_ordinal": ordinal,
                        "failing_execution_alias": canonical_sha256(execution_id)[:16],
                    },
                )
                raise
            fact, _sequence, _generation, has_writer, has_tool_attempt = (
                self._read_managed_web_plan_fact(execution_id)
            )
            if fact is None and has_writer:
                raise KernelDormantError(
                    "startup cannot reopen a legacy B12 writer without its managed plan"
                )
            if envelope is not None and envelope.descriptor_refs:
                selected_web = {
                    WEB_SEARCH_DESCRIPTOR_REF,
                    WEB_OPEN_DESCRIPTOR_REF,
                } & set(envelope.descriptor_refs)
                if selected_web:
                    if fact is None:
                        if has_tool_attempt:
                            raise KernelDormantError(
                                "startup web tool Attempt lacks its durable managed runtime plan"
                            )
                        # Disclosure precedes runtime creation.  Preserve lazy
                        # composition until an actual tool Step needs the graph.
                        continue
                    self._assert_managed_web_plan_fact(fact)
                self.compose_tool_runtime(
                    execution_id=execution_id,
                    envelope=envelope,
                )
            elif fact is not None:
                self._assert_managed_web_plan_fact(fact)
                self.compose_web_runtime(execution_id=execution_id)

    def startup(
        self,
        mutable_execution_ids: tuple[str, ...] | None = None,
    ) -> B04StartupRecoveryResult:
        self._assert_integrity()
        with self._startup_lock:
            if self._startup_failure is not None:
                raise KernelConflictError("this kernel startup previously failed") from self._startup_failure
            if self._startup_completed is not None:
                return self._startup_completed
            try:
                result = self._startup_once(mutable_execution_ids)
            except Exception as error:
                object.__setattr__(self, "_startup_failure", error)
                raise
            if result.startup_state == "handoff_complete":
                object.__setattr__(self, "_startup_completed", result)
            return result

    def _startup_once(
        self, mutable_execution_ids: tuple[str, ...] | None,
    ) -> B04StartupRecoveryResult:
        coordinator = self._startup_coordinator
        assert coordinator is not None
        preflight_execution_ids = self.task_store.list_live_execution_ids()
        self._restore_durable_tool_runtime_graphs(preflight_execution_ids)
        with coordinator.startup_authority() as authority:
            execution_ids = self.task_store.list_live_execution_ids()
            child_controllers: Mapping[str, object]
            if self._child_runtime_binding is None:
                child_controllers = {}
            else:
                child_controllers = (
                    self._child_runtime_binding.startup_recovery_controllers(
                        execution_ids
                    )
                )
            downstream = coordinator._compose_downstream_recovery_port(
                startup_authority=authority,
                effect_queue=self.effect_queue,
                provider_recovery_port=(
                    self._provider_binding.require_startup_recovery_port()
                ),
                b09_gateways=dict(self._tool_gateways),
                b08_controllers=dict(child_controllers),
            )
            result = coordinator.recover(
                mutable_execution_ids,
                startup_authority=authority,
                downstream_port=downstream,
                _close_previous_tasks=True,
            )
        driver = self._task_driver
        if type(driver) is not _TaskRuntimeDriver:
            raise KernelDormantError("Task runtime driver is not composed")
        if result.startup_state != "handoff_complete":
            return result
        live_epoch_request = self._live_epoch_request
        if (
            type(live_epoch_request) is not _LiveRuntimeEpochRequest
            or not self.task_store._kernel_live_epoch_is_owned(
                self,
                live_epoch_request,
            )
        ):
            raise KernelDormantError(
                "startup handoff did not retain the kernel live epoch"
            )
        driver.close_previous_tasks_once(result.live_inventory_execution_ids)
        driver.start(recovery_execution_ids=())
        return result

    def _drive_admitted_execution(
        self,
        execution_id: str,
        *,
        max_driver_cycles: int = 64,
    ):
        """Private B04/B05 run-loop entry; B14 ports are intentionally absent."""

        self._assert_integrity()
        driver = self._task_driver
        if type(driver) is not _TaskRuntimeDriver:
            raise KernelDormantError("Task runtime driver is not composed")
        return driver.drive(
            execution_id,
            max_driver_cycles=max_driver_cycles,
        )

    def _accept_authenticated_beichen_reply(
        self,
        reply,
        *,
        command_id: str,
    ):
        """Private core ingress; B14 remains responsible for transport auth."""

        self._assert_integrity()
        driver = self._task_driver
        if type(driver) is not _TaskRuntimeDriver:
            raise KernelDormantError("Task runtime driver is not composed")
        return driver.accept_authenticated_beichen_reply(
            reply,
            command_id=command_id,
        )


def _kernel_owns_composition(
    binding: object,
    composition: WorkbenchV2ProductionComposition,
) -> bool:
    exact = (
        _composition_kernel_binding_is_exact(
            composition._kernel_binding,
            composition,
            binding,
        )
        if type(binding) is WorkbenchV2ProductionKernel
        else _composition_kernel_binding_is_exact(binding, composition)
    )
    return bool(
        exact
        and _production_component_ready(
            composition.b06_verifier,
            role="b06_verifier",
            reader=composition.lifecycle,
        )
    )


def _kernel_can_issue_provider_components(
    kernel: object,
    *,
    task_store: TaskExecutionStore,
    runtime: WorkbenchRuntime,
    effect_queue: DurableEffectClaimQueue,
    executor: object | None = None,
    startup_port: object | None = None,
) -> bool:
    """Activation-only check used by the provider module's private issuer."""

    if (
        type(kernel) is not WorkbenchV2ProductionKernel
        or not _kernel_is_issued(kernel)
        or not kernel._activation_is_open()
        or kernel._sealed
        or not _composition_kernel_binding_is_exact(
            kernel.composition._kernel_binding,
            kernel.composition,
            kernel,
        )
        or kernel.task_store is not task_store
        or kernel._provider_runtime is not runtime
        or kernel.effect_queue is not effect_queue
        or kernel._provider_binding is not None
    ):
        return False
    if executor is not None and (
        getattr(executor, "_production_kernel", None) is not kernel
        or getattr(executor, "_task_store", None) is not task_store
        or getattr(executor, "_runtime", None) is not runtime
        or getattr(executor, "_effect_queue", None) is not effect_queue
    ):
        return False
    return bool(
        startup_port is None
        or (
            executor is not None
            and getattr(startup_port, "_executor", None) is executor
        )
    )


def _kernel_can_issue_child_runtime_ingress(
    kernel: object,
    *,
    runtime: WorkbenchRuntime,
    executor: object,
) -> bool:
    """Activation-only claim for the Child view of the shared executor."""

    binding = getattr(kernel, "_child_runtime_binding", None)
    adapter = getattr(binding, "_runtime_port", None)
    return bool(
        type(kernel) is WorkbenchV2ProductionKernel
        and _kernel_is_issued(kernel)
        and kernel._activation_is_open()
        and not kernel._sealed
        and kernel._provider_runtime is runtime
        and kernel._child_runtime is runtime
        and kernel._provider_binding is not None
        and getattr(adapter, "_raw_port", None) is executor
        and getattr(executor, "_runtime", None) is runtime
        and getattr(executor, "_production_kernel", None) is kernel
        and getattr(executor, "_runtime_ingress_bound", None) is False
    )


def _kernel_can_claim_provider_runtime(
    kernel: object,
    *,
    runtime: WorkbenchRuntime,
) -> bool:
    """One-way retained-runtime claim during the kernel activation window."""

    if _is_current_task_kernel(kernel):
        return bool(_kernel_is_issued(kernel) and kernel._activation_is_open()
                    and kernel._provider_runtime is runtime
                    and getattr(runtime, "_v2_provider_kernel_owner", None) is None
                    and _v2_owned_runtime_is_unclaimed(runtime))

    return bool(
        type(kernel) is WorkbenchV2ProductionKernel
        and _kernel_is_issued(kernel)
        and kernel._activation_is_open()
        and not kernel._sealed
        and kernel._provider_runtime is runtime
        and kernel._provider_binding is None
        and getattr(runtime, "_v2_provider_kernel_owner", None) is None
        and _v2_owned_runtime_is_unclaimed(runtime)
    )


def _is_current_task_kernel(kernel: object) -> bool:
    from .task_runtime_kernel import CurrentTaskProductionKernel
    return type(kernel) is CurrentTaskProductionKernel


def _kernel_can_issue_current_provider(kernel: object, *, runtime, executor) -> bool:
    return bool(
        _is_current_task_kernel(kernel) and _kernel_is_issued(kernel)
        and kernel._activation_is_open()
        and kernel._provider_runtime is runtime
        and kernel._current_provider_executor is executor
        and executor._production_kernel is kernel and executor._runtime is runtime
    )


def _kernel_consume_current_provider_dispatch(
    kernel: object, *, executor, owner, token, request,
) -> bool:
    if not _is_current_task_kernel(kernel) or not _kernel_is_issued(kernel):
        return False
    return kernel._consume_provider_dispatch(executor, owner, token, request)


def _kernel_can_issue_provider_projector(
    kernel: object,
    *,
    proof_port: object,
) -> bool:
    """Activation-only proof that the projector wraps the exact provider port."""

    return bool(
        type(kernel) is WorkbenchV2ProductionKernel
        and _kernel_is_issued(kernel)
        and kernel._activation_is_open()
        and not kernel._sealed
        and _composition_kernel_binding_is_exact(
            kernel.composition._kernel_binding,
            kernel.composition,
            kernel,
        )
        and kernel._proposal_projector is None
        and kernel._provider_binding is not None
        and kernel._provider_binding.provider_executor is proof_port
        and getattr(proof_port, "_production_kernel", None) is kernel
    )


def _kernel_owns_web_runtime(
    kernel: object,
    runtime: WebRuntimeComposition,
) -> bool:
    if (
        type(kernel) is not WorkbenchV2ProductionKernel
        or not _kernel_is_issued(kernel)
        or type(runtime) is not WebRuntimeComposition
    ):
        return False
    execution_id = getattr(runtime.repository, "execution_id", None)
    with kernel._management_lock:
        return bool(
            kernel._web_runtimes.get(execution_id) is runtime
            and kernel._web_gateways.get(execution_id) is not None
            and kernel._b12_authorities.get(execution_id) is not None
        )


def _kernel_can_issue_web_runtime(
    kernel: object,
    *,
    management_root: object,
    execution_id: str,
    runtime: WebRuntimeComposition | None = None,
) -> bool:
    """Current-thread staging proof for the private B12 production factory."""

    if (
        type(kernel) is not WorkbenchV2ProductionKernel
        or not _kernel_is_issued(kernel)
        or kernel._web_root is not management_root
        or kernel._web_staged_execution_id != execution_id
        or kernel._web_staging_thread_id != threading.get_ident()
        or execution_id in kernel._web_runtimes
    ):
        return False
    if runtime is None:
        return kernel._web_staged_runtime is None
    return bool(
        type(runtime) is WebRuntimeComposition
        and kernel._web_staged_runtime is runtime
        and runtime.repository.execution_id == execution_id
    )


def _unwrap_kernel_b12_finalization_authority(
    binding: object,
    *,
    task_store: TaskExecutionStore,
    lifecycle: object,
    final_store: FinalLedgerStore,
) -> _B12WebFinalizationAuthority:
    if type(binding) is not _KernelB12FinalizationAuthority:
        raise KernelConflictError(
            "B12 finalization requires the concrete kernel authority binding"
        )
    kernel = binding._kernel
    if (
        not _kernel_is_issued(kernel)
        or binding._task_store is not task_store
        or binding._lifecycle is not lifecycle
        or binding._final_store is not final_store
        or kernel._b12_authorities.get(binding.execution_id) is not binding
        or type(binding._authority) is not _B12WebFinalizationAuthority
        or binding._authority._store is not task_store
        or binding._authority.execution_id != binding.execution_id
    ):
        raise KernelConflictError(
            "B12 finalization authority is forged, foreign, or stale"
        )
    runtime = kernel._web_runtimes.get(binding.execution_id)
    if (
        runtime is None
        or runtime._finalization_authority_for_kernel(kernel)
        is not binding._authority
    ):
        raise KernelConflictError(
            "B12 finalization authority lost its exact runtime writer"
        )
    return binding._authority


def _kernel_finalization_resolver_is_exact(
    resolver: object,
    *,
    task_store: TaskExecutionStore,
    lifecycle: object,
    final_store: FinalLedgerStore,
    identity_allocator: IdentityAllocator,
) -> bool:
    return bool(
        type(resolver) is _KernelFinalizationResolver
        and _kernel_is_issued(resolver._kernel)
        and resolver._kernel._finalization_resolver is resolver
        and resolver._task_store is task_store
        and resolver._lifecycle is lifecycle
        and resolver._final_store is final_store
        and resolver._identity_allocator is identity_allocator
    )


def _claim_child_runtime_kernel_issuer(
    kernel: object,
    *,
    task_store: TaskExecutionStore,
    lifecycle: object,
    budget_governor: object,
) -> _KernelChildRuntimeIssuer:
    if (
        type(kernel) is not WorkbenchV2ProductionKernel
        or not _kernel_is_issued(kernel)
        or kernel.task_store is not task_store
        or kernel.composition.lifecycle is not lifecycle
        or kernel.composition.budget_governor is not budget_governor
        or type(kernel._child_runtime_issuer) is not _KernelChildRuntimeIssuer
    ):
        raise KernelConflictError(
            "B08 child runtime issuer requires the exact production kernel"
        )
    kernel._child_runtime_issuer._claim_once()
    return kernel._child_runtime_issuer


def _issue_kernel_child_provider_execution_adapter(
    issuer: object,
    *,
    raw_port: object,
) -> KernelChildProviderExecutionAdapter:
    if type(issuer) is not _KernelChildRuntimeIssuer:
        raise KernelConflictError(
            "Child provider adapter requires the consumed kernel issuer"
        )
    with issuer._lock:
        if (
            not issuer._claimed
            or issuer._adapter_issued
            or not _kernel_child_runtime_issuer_is_exact(
                issuer,
                kernel=issuer._kernel,
            )
        ):
            raise KernelConflictError(
                "Child provider adapter requires the consumed kernel issuer"
            )
        object.__setattr__(issuer, "_adapter_issued", True)
        try:
            return KernelChildProviderExecutionAdapter(
                kernel=issuer._kernel,
                raw_port=raw_port,
                _capability=_KERNEL_CHILD_ADAPTER_CAPABILITY,
            )
        except Exception:
            object.__setattr__(issuer, "_adapter_issued", False)
            raise


def _kernel_child_runtime_issuer_is_exact(
    issuer: object,
    *,
    kernel: object,
) -> bool:
    return bool(
        type(kernel) is WorkbenchV2ProductionKernel
        and _kernel_is_issued(kernel)
        and type(issuer) is _KernelChildRuntimeIssuer
        and issuer._kernel is kernel
        and kernel._child_runtime_issuer is issuer
    )


__all__ = [
    "KernelConflictError",
    "KernelDormantError",
    "KernelError",
    "KernelManagedChildPolicy",
    "KernelWebRuntimePlan",
    "WorkbenchV2ControlPort",
    "WorkbenchV2ProductionKernel",
    "WorkbenchV2TaskPort",
    "create_workbench_v2_production_kernel",
]
