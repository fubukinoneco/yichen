from __future__ import annotations

import hashlib
import json
import re
import threading
import time
from collections.abc import Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from types import MappingProxyType
from typing import Literal, Self

from pydantic import Field, JsonValue, ValidationInfo, model_serializer, model_validator

from .accepted_domain_payload import remember_domain_payload
from .store.projections import projection_event_value
from ..contracts import JobRequest, Operation
from ..runtime import (
    WorkbenchRuntime,
    _bind_v2_owned_runtime_executor,
    _invoke_v2_owned_runtime,
    _v2_owned_runtime_is_unclaimed,
    _v2_owned_runtime_owner_is_exact,
)
from .budget import B06_AUTHORITY_REF, BudgetGovernor, ReservationKind
from .children import (
    ChildArtifactAuthorityPort,
    ChildCompletionReport,
    ChildCompletionSource,
    ChildCurrentTimeAuthorityPort,
    ChildDispatchReceipt,
    ChildInputEnvelope,
    ChildModelArtifactHandle,
    ChildModelInputPayload,
    ChildModelRoute,
    ChildModelToolDescriptor,
    ChildResultConsumeAuthorization,
    ChildRuntimeCancelReceipt,
    ChildRuntimeCleanupReceipt,
    ChildRuntimeLaunchAbortReceipt,
    ChildRuntimeLaunchNotExecutedError,
    ChildRuntimeLaunchRequest,
    ChildRuntimeLease,
    ChildRuntimeObservation,
    ChildRuntimeObservationState,
    ChildSpawnRequest,
    ChildToolCall,
    ChildToolExecutionPort,
    ChildToolIntent,
    ChildTurn,
    ChildTurnAction,
    ChildTurnProtocolError,
    ChildTurnTranscript,
    build_child_assignment_messages,
    child_turn_correction_message,
    parse_child_turn,
)
from .compaction import calculate_effective_context_target
from .context_contracts import estimate_provider_neutral_context_tokens_from_size
from .completion_outbox import DurableCompletionNotifier
from .contracts import (
    AgentExecutionOwner,
    AcceptanceContract,
    ArtifactRef,
    BudgetVector,
    CHILD_FRAMEWORK_USAGE_METHOD_V4,
    ChildAssignment,
    ChildTerminalMeasurementMethodRef,
    ChildWorkDisposition,
    ParentReviewDisposition,
    ProvenanceRef,
    ProvenanceSourceKind,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .delegation import (
    B06ChildTranchePort,
    B08BarrierVerifier,
    B08ChildClosureVerifier,
    B08ChildUsageMeasurementVerifier,
    B08DispatchBindingVerifier,
    B08DomainVerifier,
    B08UnpublishedChildTrancheVerifier,
    ChildAuthorizationError,
    ChildDelegationController,
)
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .generated_digests import create_with_digests, set_or_check_digest
from .provider_media import ManagedProviderInputMaterializer
from .lifecycle import (
    CHILD_CONTROLLER_AUTHORITY_REF,
    LifecycleController,
    LifecycleView,
    _CrossProcessFileLock,
    _LIFECYCLE_INTERNAL_CAPABILITY,
)
from .name_catalog import NameCatalog
from .measurements import (
    MeasuredBudgetVector,
)
from .store.events import LedgerEvent
from .store.records import LedgerTransaction
from .store.identity_allocator import IdentityAllocator
from .store.store import (
    IdempotencyConflictError,
    ImmutableJsonLedger,
    LedgerConflictError,
    LedgerCorruptionError,
    StoreError,
    TaskExecutionStore,
    _PinnedDirectoryAuthority,
    _StartupAuthorityGate,
)
from .timing_diagnostics import record_timeline_event


CHILD_RUNTIME_SCHEMA_VERSION: Literal["1.0"] = "1.0"
CHILD_RUNTIME_RESULT_MEDIA_TYPE = (
    "application/vnd.yichen.child-runtime-result+json"
)
CHILD_RUNTIME_MEASUREMENT_METHOD = CHILD_FRAMEWORK_USAGE_METHOD_V4

_RUNTIME_LEDGER_KIND = "b08_child_runtime"
_CLAIMED_EVENT = "b08.child_runtime.claimed"
_LAUNCH_ABORTED_EVENT = "b08.child_runtime.launch_aborted"
_PHYSICAL_STARTED_EVENT = "b08.child_runtime.physical_started"
_LEASED_EVENT = "b08.child_runtime.leased"
_TERMINAL_EVENT = "b08.child_runtime.terminal"
_OBSERVED_EVENT = "b08.child_runtime.observed"
_CANCELLED_EVENT = "b08.child_runtime.cancelled"
_CLEANED_EVENT = "b08.child_runtime.cleaned"
_TURN_RECORDED_EVENT = "b08.child_runtime.turn_recorded"
_TOOL_INTENT_RECORDED_EVENT = "b08.child_runtime.tool_intent_recorded"
_TOOL_RESULT_RECORDED_EVENT = "b08.child_runtime.tool_result_recorded"
_COMPACTION_RECORDED_EVENT = "b08.child_runtime.compaction_recorded"

_CHILD_ROLLING_COMPACTION_SYSTEM_INSTRUCTION = (
    "Rewrite the supplied current Child-agent context as one materially shorter, "
    "complete rolling handoff note for the same Child agent to continue this exact "
    "assignment. Preserve the objective and completion contract, durable decisions, "
    "completed work, important tool results or artifact references, current problems, "
    "and remaining work. Merge any earlier rolling note with the newer work, remove "
    "stale or superseded detail, and do not invent facts. Return only the new rolling "
    "handoff note in plain text."
)

_RUNTIME_INVOCATION_NOT_FOUND = "llm.workbench.invocation_not_found"
_CHILD_JOB_SCOPE_ABSENT = "llm.workbench.v2_child_job_scope_invalid"
_PROVIDER_CONTEXT_LENGTH_UNSUPPORTED = "llm.provider_context_length_unsupported"
_PROVIDER_CONTEXT_LENGTH_GUIDANCE = (
    _PROVIDER_CONTEXT_LENGTH_UNSUPPORTED
    + ": The selected model or provider rejected the current input length. "
    "Lower the Workbench context width or choose a model that supports it."
)

_CONSUME_LEDGER_KIND = "b08_child_consume_authorization"
_CONSUME_AUTHORIZED_EVENT = "b08.child_consume.authorized"

_BINDING_ISSUER = object()
_RUNTIME_OWNER = object()
_PRIVATE_RESULT_KEY_PARTS = frozenset(
    {
        "adapter",
        "api_key",
        "authorization",
        "channel",
        "cookie",
        "credential",
        "password",
        "provider",
        "raw_error",
        "secret",
        "token",
    }
)


class ChildRuntimeError(RuntimeError):
    code = "llm.workbench.v2.child_runtime_error"


class ChildRuntimeDormantError(ChildRuntimeError):
    code = "llm.workbench.v2.child_runtime_dormant"


class ChildRuntimeBindingError(ChildRuntimeError):
    code = "llm.workbench.v2.child_runtime_binding_invalid"


class ChildContextTooLargeError(ChildRuntimeError):
    """The complete approved Child assignment cannot fit the selected width."""

    code = "llm.workbench.v2.child_context_too_large"
    retryable = True

    def __init__(
        self,
        *,
        estimated_tokens: int,
        effective_input_limit_tokens: int,
    ) -> None:
        self.estimated_tokens = estimated_tokens
        self.effective_input_limit_tokens = effective_input_limit_tokens
        self.main_action = (
            "Revise the delegated objective or acceptance contract into a shorter "
            "Child assignment, or increase the Workbench context width for a new task."
        )
        super().__init__(
            "The complete Child assignment is wider than the selected Workbench "
            f"context ({estimated_tokens} > "
            f"{effective_input_limit_tokens} estimated tokens). {self.main_action}"
        )


class ChildRuntimeConflictError(ChildRuntimeError):
    code = "llm.workbench.v2.child_runtime_conflict"


class ChildRuntimeCorruptionError(ChildRuntimeError):
    code = "llm.workbench.v2.child_runtime_corrupt"


def _runtime_record_is_absent(error: BaseException) -> bool:
    """Recognize exact retained-runtime evidence that this Child has no job."""

    return bool(
        (
            type(error) is KeyError
            and error.args == (_RUNTIME_INVOCATION_NOT_FOUND,)
        )
        or (
            type(error) is RuntimeError
            and error.args == (_CHILD_JOB_SCOPE_ABSENT,)
        )
    )


class ChildRuntimeRouteRegistration(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = CHILD_RUNTIME_SCHEMA_VERSION
    model_option_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    channel_id: str = Field(min_length=1, max_length=128)
    model_id: str = Field(min_length=1, max_length=128)
    definition_fingerprint: str = Field(pattern=SHA256_PATTERN)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    physical_route_sha256: str = Field(pattern=SHA256_PATTERN)
    registration_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def from_provider_registration(
        cls,
        *,
        runtime: WorkbenchRuntime,
        provider_registration,
    ) -> "ChildRuntimeRouteRegistration":
        from .provider_runtime import ProviderRuntimeRouteRegistration

        if type(runtime) is not WorkbenchRuntime:
            raise ChildRuntimeBindingError(
                "Child route requires the retained WorkbenchRuntime"
            )
        if type(provider_registration) is not ProviderRuntimeRouteRegistration:
            raise ChildRuntimeBindingError(
                "Child route requires one physical provider registration"
            )
        route = provider_registration.route
        binding = provider_registration.private_route_binding
        channel = next(
            (
                item
                for item in runtime.route_definitions().channels
                if item.channel_id == binding.channel_id
            ),
            None,
        )
        model = next(
            (
                item
                for item in (() if channel is None else channel.models)
                if item.model_id == binding.model_id
            ),
            None,
        )
        if channel is None or model is None:
            raise ChildRuntimeBindingError("Child route is not registered in runtime")
        definition = runtime.route_definition_fingerprint(channel, model)
        if definition != binding.definition_fingerprint:
            raise ChildRuntimeBindingError(
                "Child route provider definition is stale"
            )
        values = {
            "model_option_ref": route.model_option_ref,
            "channel_id": binding.channel_id,
            "model_id": binding.model_id,
            "definition_fingerprint": definition,
            "private_route_fingerprint": route.private_route_fingerprint,
            "physical_route_sha256": provider_registration.physical_route_sha256,
        }
        return cls(
            **values,
            registration_sha256=canonical_sha256(
                {"schema_version": "1.0", **values}
            ),
        )

    @model_validator(mode="after")
    def validate_registration(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"registration_sha256"})
        if canonical_sha256(unsigned) != self.registration_sha256:
            raise ValueError("Child runtime route digest does not match")
        return self


class ManagedChildRuntimeRouteRegistry:
    """Management-time-only sealed map from logical model to private route."""

    def __init__(
        self,
        *,
        runtime: WorkbenchRuntime,
        registrations: tuple[ChildRuntimeRouteRegistration, ...],
        provider_registrations: tuple[object, ...] = (),
    ) -> None:
        if type(runtime) is not WorkbenchRuntime or not registrations:
            raise ChildRuntimeBindingError(
                "Child runtime route registry requires one retained runtime route"
            )
        routes: dict[str, ChildRuntimeRouteRegistration] = {}
        definitions = runtime.route_definitions()
        for registration in registrations:
            if type(registration) is not ChildRuntimeRouteRegistration:
                raise ChildRuntimeBindingError(
                    "Child runtime registry accepts exact registrations only"
                )
            if registration.model_option_ref in routes:
                raise ChildRuntimeBindingError(
                    "Child model_option_ref is registered more than once"
                )
            channel = next(
                (
                    item
                    for item in definitions.channels
                    if item.channel_id == registration.channel_id
                ),
                None,
            )
            model = next(
                (
                    item
                    for item in (() if channel is None else channel.models)
                    if item.model_id == registration.model_id
                ),
                None,
            )
            if (
                channel is None
                or model is None
                or runtime.route_definition_fingerprint(channel, model)
                != registration.definition_fingerprint
            ):
                raise ChildRuntimeBindingError(
                    "Child runtime route definition is stale or foreign"
                )
            routes[registration.model_option_ref] = registration
        self._runtime = runtime
        self._routes = MappingProxyType(routes)
        self.registry_sha256 = canonical_sha256(
            [routes[key].model_dump(mode="json") for key in sorted(routes)]
        )
        bindings = {}
        for provider in provider_registrations:
            candidate = ChildRuntimeRouteRegistration.from_provider_registration(
                runtime=runtime, provider_registration=provider,
            )
            if routes.get(candidate.model_option_ref) != candidate:
                raise ChildRuntimeBindingError("Child accounting route is foreign")
            bindings[candidate.model_option_ref] = provider.private_route_binding
        self._accounting_bindings = MappingProxyType(bindings)
        self._accounting_sha256 = canonical_sha256(
            {key: binding.model_dump(mode="json") for key, binding in bindings.items()}
        )
        self._accepted_registry = (
            self._routes, self.registry_sha256,
            self._accounting_bindings, self._accounting_sha256,
        )
        self._registered_model_refs = tuple(sorted(routes))
        self._sealed = True

    def _assert_registry_integrity(self) -> None:
        routes, digest, accounting, accounting_digest = self._accepted_registry
        if (
            not self._sealed or self._routes is not routes
            or self.registry_sha256 != digest
            or self._accounting_bindings is not accounting
            or self._accounting_sha256 != accounting_digest
        ):
            raise ChildRuntimeBindingError("Child route registry integrity drifted")

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ChildRuntimeBindingError("Child route registry is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Child route registry cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child route registry cannot be copied")

    def __reduce__(self):
        raise TypeError("Child route registry cannot be serialized")

    @property
    def registered_model_refs(self) -> tuple[str, ...]:
        """Return the exact management-registered logical Child model set."""

        self._assert_registry_integrity()
        return self._registered_model_refs

    def resolve(self, model_option_ref: str) -> ChildRuntimeRouteRegistration:
        registration = self._routes.get(model_option_ref)
        if registration is None:
            raise ChildRuntimeBindingError("Child logical model is not registered")
        # The exact retained runtime route was checked while the management
        # registry was built. Runtime configuration is immutable thereafter;
        # execution uses the purpose-bound Child ingress rather than reopening
        # the provider-owned management surface.
        if self._runtime.health().get("running") is not True:
            raise ChildRuntimeBindingError(
                "Child runtime route registration is not currently available"
            )
        return registration

    def accounting_binding(self, registration: ChildRuntimeRouteRegistration):
        self._assert_registry_integrity()
        if (
            self._routes.get(registration.model_option_ref) != registration
        ):
            raise ChildRuntimeBindingError("Child accounting route binding changed")
        return self._accounting_bindings.get(registration.model_option_ref)


class CanonicalChildArtifactAuthority:
    def __init__(self, task_store: TaskExecutionStore) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise ChildRuntimeBindingError(
                "Child artifact authority requires the canonical Task store"
            )
        self.task_store = task_store
        self.data_root = task_store.data_root

    def verify_report(self, report: ChildCompletionReport) -> bool:
        if type(report) is not ChildCompletionReport:
            return False
        artifacts = tuple(
            dict.fromkeys(
                (
                    *report.artifacts,
                    *(
                        artifact
                        for effect in report.effects
                        for artifact in effect.artifacts
                    ),
                )
            )
        )
        try:
            for artifact in artifacts:
                content = self.task_store.read_artifact(
                    report.task_execution_id,
                    artifact,
                )
                if (
                    len(content) != artifact.size_bytes
                    or hashlib.sha256(content).hexdigest() != artifact.sha256
                ):
                    return False
        except Exception:
            return False
        artifact_digests = {item.sha256 for item in artifacts}
        return bool(
            all(item.content_sha256 in artifact_digests for item in report.evidence)
            and all(
                effect.owner.task_execution_id == report.task_execution_id
                and effect.owner.identity == report.child_identity
                and effect.owner.assignment_id == report.assignment_id
                for effect in report.effects
            )
        )


class _ChildCurrentTimeAuthority:
    __slots__ = ("_governor", "_lifecycle")

    def __init__(
        self,
        *,
        governor: BudgetGovernor,
        lifecycle: LifecycleController,
    ) -> None:
        if (
            type(governor) is not BudgetGovernor
            or type(lifecycle) is not LifecycleController
            or governor._reader is not lifecycle
            or governor._authority_ref != B06_AUTHORITY_REF
        ):
            raise ChildRuntimeBindingError(
                "Child current time must be the production B06 clock"
            )
        governor._require_composed()
        self._governor = governor
        self._lifecycle = lifecycle

    def read_current_time_unix_ms(self, task_execution_id: str) -> int:
        del task_execution_id
        if self._governor._reader is not self._lifecycle:
            raise ChildRuntimeBindingError("Child current-time authority changed")
        value = self._governor._clock()
        if type(value) is not int or value < 0:
            raise ChildRuntimeCorruptionError(
                "production B06 clock returned a non-canonical value"
            )
        return value


class _ChildRuntimeIdentity(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    identity_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        assignment_id: str,
        generation: int,
    ) -> "_ChildRuntimeIdentity":
        values = {
            "execution_id": execution_id,
            "assignment_id": assignment_id,
            "generation": generation,
        }
        return create_with_digests(
            cls, digest_fields=("identity_sha256",), **values,
        )

    @model_validator(mode="after")
    def validate_identity(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"identity_sha256"})
        set_or_check_digest(
            self, info, "identity_sha256", canonical_sha256(unsigned),
            "Child runtime identity digest does not match",
        )
        return self


def _owned_child_runtime_identity(
    task_store: TaskExecutionStore,
    *,
    execution_id: str,
    assignment_id: str,
    generation: int,
) -> _ChildRuntimeIdentity:
    if (
        type(generation) is not int
        or type(assignment_id) is not str
        or type(execution_id) is not str
    ):
        raise ChildRuntimeBindingError("Child runtime identity key is not canonical")
    return task_store._cached_live_value(
        execution_id,
        f"child-runtime-identity:{assignment_id}",
        generation,
        lambda: _ChildRuntimeIdentity.create(
            execution_id=execution_id,
            assignment_id=assignment_id,
            generation=generation,
        ),
        immutable=True,
        replace_namespace=True,
    )


class _ChildRuntimeClaimedFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    launch_request: ChildRuntimeLaunchRequest
    launch_request_sha256: str = Field(pattern=SHA256_PATTERN)
    route_registration: ChildRuntimeRouteRegistration
    job_id: str = Field(min_length=1, max_length=128)
    job_step_id: str = Field(min_length=1, max_length=128)
    job_request_sha256: str = Field(pattern=SHA256_PATTERN)
    claimed_at_unix_ms: int = Field(ge=0)
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None = None
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.measurement_method_ref is None:
            payload.pop("measurement_method_ref", None)
        return payload

    @model_validator(mode="after")
    def validate_claim(self) -> Self:
        context = self.launch_request.context
        if (
            canonical_sha256(self.launch_request) != self.launch_request_sha256
            or context.task_execution_id != self.identity.execution_id
            or context.assignment_id != self.identity.assignment_id
            or self.launch_request.generation != self.identity.generation
            or context.model_option_ref
            != self.route_registration.model_option_ref
        ):
            raise ValueError("Child runtime claim binding conflicts")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime claim digest does not match")
        return self


class _ChildRuntimePhysicalStartFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    allocation_proof: dict[str, JsonValue]
    allocation_proof_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    started_at_unix_ms: int = Field(ge=0)
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if (
            canonical_sha256(self.allocation_proof)
            != self.allocation_proof_sha256
            or canonical_sha256(unsigned) != self.fact_sha256
        ):
            raise ValueError("Child physical-start digest does not match")
        return self


class _ChildRuntimeLaunchAbortedFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    receipt: ChildRuntimeLaunchAbortReceipt
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.receipt.task_execution_id != self.identity.execution_id
            or self.receipt.assignment_id != self.identity.assignment_id
            or self.receipt.attempted_generation != self.identity.generation
            or self.receipt.claimed_fact_sha256 != self.claimed_fact_sha256
        ):
            raise ValueError("Child launch abort belongs to another runtime claim")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child launch-abort fact digest does not match")
        return self


class _ChildRuntimeLeaseFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    lease: ChildRuntimeLease
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.lease.task_execution_id != self.identity.execution_id
            or self.lease.assignment_id != self.identity.assignment_id
            or self.lease.generation != self.identity.generation
        ):
            raise ValueError("Child runtime lease belongs to another identity")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime lease fact digest does not match")
        return self


class _ChildRuntimeTurnFact(WorkbenchV2Contract):
    """One durable model turn and, when needed, its next request."""

    identity: _ChildRuntimeIdentity
    transcript: ChildTurnTranscript
    request_input: dict[str, JsonValue]
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    response_output: dict[str, JsonValue] | None = None
    turn: ChildTurn | None = None
    protocol_error: str | None = Field(default=None, max_length=192)
    next_job_id: str | None = Field(default=None, max_length=128)
    next_job_step_id: str | None = Field(default=None, max_length=128)
    next_input: dict[str, JsonValue] | None = None
    next_request_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    next_request_kind: Literal["turn", "compaction"] | None = None
    pending_user_message: str | None = Field(default=None, max_length=65_536)
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_turn(self) -> Self:
        if (
            self.transcript.turn_index < 0
            or not self.request_input
            or self.transcript.request_sha256 != self.request_sha256
            or (self.turn is None) == (self.protocol_error is None)
        ):
            raise ValueError("Child runtime turn fact binding is invalid")
        next_values = (
            self.next_job_id,
            self.next_job_step_id,
            self.next_request_sha256,
        )
        if any(item is None for item in next_values) and any(
            item is not None for item in next_values
        ):
            raise ValueError("Child runtime next turn is incomplete")
        if all(item is not None for item in next_values):
            kind = self.next_request_kind or "turn"
            if self.next_request_kind is not None and not self.pending_user_message:
                raise ValueError("Child continuation lacks its durable user message")
            if kind == "compaction" and not self.pending_user_message:
                raise ValueError("Child compaction lacks its pending continuation")
        elif (
            self.next_input is not None
            or self.next_request_kind is not None
            or self.pending_user_message is not None
        ):
            raise ValueError("Child next-request metadata lacks a request")
        if self.turn is not None:
            expected_tool_ref = (
                self.turn.tool_call.tool_ref
                if self.turn.action is ChildTurnAction.TOOL_CALL
                and self.turn.tool_call is not None
                else None
            )
            if self.transcript.action is not self.turn.action or self.transcript.tool_ref != expected_tool_ref:
                raise ValueError("Child runtime turn transcript does not match action")
        if self.turn is None and self.transcript.correction is None:
            raise ValueError("Child runtime protocol correction is not recorded")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime turn fact digest does not match")
        return self


class _ChildRuntimeToolIntentFact(WorkbenchV2Contract):
    """A Child tool decision persisted before any physical B09 work."""

    identity: _ChildRuntimeIdentity
    intent: ChildToolIntent
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.intent.task_execution_id != self.identity.execution_id
            or self.intent.assignment_id != self.identity.assignment_id
            or self.intent.runtime_generation != self.identity.generation
        ):
            raise ValueError("Child tool intent belongs to another runtime")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child tool intent fact digest does not match")
        return self


class _ChildRuntimeToolResultFact(WorkbenchV2Contract):
    """The business projection returned by the existing B09 Attempt."""

    identity: _ChildRuntimeIdentity
    turn_index: int = Field(ge=0)
    attempt_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    model_result: JsonValue
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child tool result fact digest does not match")
        return self


class _ChildRuntimeCompactionFact(WorkbenchV2Contract):
    """One completed same-route model rewrite and its bounded continuation."""

    identity: _ChildRuntimeIdentity
    checkpoint_index: int = Field(ge=1)
    source_turn_index: int = Field(ge=0)
    source_request_sha256: str = Field(pattern=SHA256_PATTERN)
    next_job_id: str = Field(min_length=1, max_length=128)
    next_job_step_id: str = Field(min_length=1, max_length=128)
    next_input: dict[str, JsonValue]
    next_request_sha256: str = Field(pattern=SHA256_PATTERN)
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if not self.next_input:
            raise ValueError("Child compaction output is incomplete")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child compaction fact digest does not match")
        return self


class _ChildRuntimeTerminalFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    result_artifact: ArtifactRef
    runtime_state: Literal["succeeded", "failed"]
    report: ChildCompletionReport
    terminal_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.report.task_execution_id != self.identity.execution_id
            or self.report.assignment_id != self.identity.assignment_id
            or self.report.runtime_generation != self.identity.generation
            or self.report.source_receipt_ref != self.terminal_ref
            or self.report.artifacts != (self.result_artifact,)
        ):
            raise ValueError("Child runtime terminal report binding conflicts")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime terminal fact digest does not match")
        return self


class _ChildRuntimeObservationFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    observation: ChildRuntimeObservation
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.observation.task_execution_id != self.identity.execution_id
            or self.observation.assignment_id != self.identity.assignment_id
            or self.observation.generation != self.identity.generation
        ):
            raise ValueError("Child runtime observation belongs to another identity")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime observation fact digest does not match")
        return self


class _ChildRuntimeCancelFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    receipt: ChildRuntimeCancelReceipt
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.receipt.task_execution_id != self.identity.execution_id
            or self.receipt.assignment_id != self.identity.assignment_id
            or self.receipt.generation != self.identity.generation
        ):
            raise ValueError("Child runtime cancellation belongs to another identity")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime cancellation fact digest does not match")
        return self


class _ChildRuntimeCleanupFact(WorkbenchV2Contract):
    identity: _ChildRuntimeIdentity
    receipt: ChildRuntimeCleanupReceipt
    attempt: int = Field(ge=1)
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.receipt.task_execution_id != self.identity.execution_id
            or self.receipt.assignment_id != self.identity.assignment_id
            or self.receipt.generation not in {0, self.identity.generation}
        ):
            raise ValueError("Child runtime cleanup belongs to another identity")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child runtime cleanup fact digest does not match")
        return self


@dataclass(frozen=True, slots=True)
class _ChildRuntimeState:
    identity: _ChildRuntimeIdentity
    claimed: _ChildRuntimeClaimedFact | None = None
    launch_aborted: _ChildRuntimeLaunchAbortedFact | None = None
    physical_start: _ChildRuntimePhysicalStartFact | None = None
    lease: _ChildRuntimeLeaseFact | None = None
    terminal: _ChildRuntimeTerminalFact | None = None
    turns: tuple[_ChildRuntimeTurnFact, ...] = ()
    tool_intents: tuple[_ChildRuntimeToolIntentFact, ...] = ()
    tool_results: tuple[_ChildRuntimeToolResultFact, ...] = ()
    compactions: tuple[_ChildRuntimeCompactionFact, ...] = ()
    observations: tuple[_ChildRuntimeObservationFact, ...] = ()
    cancellations: tuple[_ChildRuntimeCancelFact, ...] = ()
    cleanups: tuple[_ChildRuntimeCleanupFact, ...] = ()


@dataclass(frozen=True, slots=True)
class _ChildRuntimeTranscriptIndex:
    """Known B08 ledger metadata retained for lazy transcript hydration."""

    identity: _ChildRuntimeIdentity
    transactions: tuple[LedgerTransaction, ...]


_RUNTIME_FACT_TYPES: dict[str, type[WorkbenchV2Contract]] = {
    _CLAIMED_EVENT: _ChildRuntimeClaimedFact,
    _LAUNCH_ABORTED_EVENT: _ChildRuntimeLaunchAbortedFact,
    _PHYSICAL_STARTED_EVENT: _ChildRuntimePhysicalStartFact,
    _LEASED_EVENT: _ChildRuntimeLeaseFact,
    _TURN_RECORDED_EVENT: _ChildRuntimeTurnFact,
    _TOOL_INTENT_RECORDED_EVENT: _ChildRuntimeToolIntentFact,
    _TOOL_RESULT_RECORDED_EVENT: _ChildRuntimeToolResultFact,
    _COMPACTION_RECORDED_EVENT: _ChildRuntimeCompactionFact,
    _TERMINAL_EVENT: _ChildRuntimeTerminalFact,
    _OBSERVED_EVENT: _ChildRuntimeObservationFact,
    _CANCELLED_EVENT: _ChildRuntimeCancelFact,
    _CLEANED_EVENT: _ChildRuntimeCleanupFact,
}


class _ChildRuntimeStore:
    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.data_root = task_store.data_root
        self._task_store = task_store
        self._root = self.data_root / "v2_child_runtime"
        self._executions_root = self._root / "executions"
        self._locks_root = self._root / ".locks"
        task_lock_root = self.data_root / "task_state_v2" / ".locks"
        with _PinnedDirectoryAuthority(
            (
                self._root,
                self._executions_root,
                self._locks_root,
                task_lock_root,
            ),
            create=True,
        ):
            pass
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_lock_root,
            authority_paths=(self._root, self._executions_root, self._locks_root),
        )
        self._startup_gate.initialize_empty_root()

    def _storage_authority(self) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (
                self.data_root,
                self._root,
                self._executions_root,
                self._locks_root,
            ),
            create=True,
        )

    def _ledger(self, identity: _ChildRuntimeIdentity) -> ImmutableJsonLedger:
        return ImmutableJsonLedger(
            self._executions_root / identity.identity_sha256,
            ledger_id=f"b08-child-runtime:{identity.identity_sha256}",
            ledger_kind=_RUNTIME_LEDGER_KIND,
            writer_lock_path=self._locks_root / f"{identity.identity_sha256}.lock",
            trusted_runtime_root=self.data_root,
        )

    @contextmanager
    def execution_guard(self, identity: _ChildRuntimeIdentity):
        with self._startup_gate.fresh_runtime_fence(), self._storage_authority():
            with _CrossProcessFileLock(
                self._locks_root / f"{identity.identity_sha256}.dispatch.lock"
            ):
                yield

    def read(self, identity: _ChildRuntimeIdentity) -> _ChildRuntimeState:
        with self._startup_gate.fresh_runtime_fence(), self._storage_authority():
            return self._read_fenced(identity)

    def _read_fenced(
        self,
        identity: _ChildRuntimeIdentity,
    ) -> _ChildRuntimeState:
        try:
            transactions = self._ledger(identity).read_transactions()
        except StoreError as exc:
            raise ChildRuntimeCorruptionError(
                "Child runtime ledger cannot be recovered"
            ) from exc
        return self._cached_state(identity, transactions)

    def _cached_state(
        self,
        identity: _ChildRuntimeIdentity,
        transactions: tuple[LedgerTransaction, ...],
        *,
        accepted_state: _ChildRuntimeState | None = None,
    ) -> _ChildRuntimeState:
        head = transactions[-1] if transactions else None
        key = (
            (head.sequence, head.transaction_sha256, head.generation)
            if head is not None else (0, None, 0)
        )
        return self._task_store._cached_live_value(
            identity.execution_id, f"child-runtime-state:{identity.identity_sha256}",
            key,
            lambda: accepted_state if accepted_state is not None else (
                self._fold_transactions(identity, transactions)
            ),
            replace_namespace=True,
        )

    @staticmethod
    def _fold_transactions(
        identity: _ChildRuntimeIdentity,
        transactions,
    ) -> _ChildRuntimeState:
        state = _ChildRuntimeState(identity=identity)
        for transaction in transactions:
            if (
                transaction.ledger_kind != _RUNTIME_LEDGER_KIND
                or len(transaction.events) != 1
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime transaction shape is invalid"
                )
            event = transaction.events[0]
            fact_type = _RUNTIME_FACT_TYPES.get(event.event_type)
            if fact_type is None:
                raise ChildRuntimeCorruptionError(
                    "Child runtime ledger contains an unknown fact"
                )
            try:
                fact = projection_event_value(fact_type, event)
            except (TypeError, ValueError) as exc:
                raise ChildRuntimeCorruptionError(
                    "Child runtime fact is invalid"
                ) from exc
            if getattr(fact, "identity", None) != identity:
                raise ChildRuntimeCorruptionError(
                    "Child runtime ledger contains a foreign identity"
                )
            state = _ChildRuntimeStore._advance(state, event.event_type, fact)
        return state

    @staticmethod
    def _advance(
        state: _ChildRuntimeState,
        event_type: str,
        fact: WorkbenchV2Contract,
    ) -> _ChildRuntimeState:
        claimed = state.claimed
        launch_aborted = state.launch_aborted
        physical = state.physical_start
        lease = state.lease
        terminal = state.terminal
        turns = state.turns
        tool_intents = state.tool_intents
        tool_results = state.tool_results
        compactions = state.compactions
        observations = state.observations
        cancellations = state.cancellations
        cleanups = state.cleanups
        if event_type == _CLAIMED_EVENT:
            if claimed is not None or not isinstance(fact, _ChildRuntimeClaimedFact):
                raise ChildRuntimeCorruptionError(
                    "Child runtime has multiple claim facts"
                )
            claimed = fact
        elif event_type == _LAUNCH_ABORTED_EVENT:
            if (
                claimed is None
                or launch_aborted is not None
                or physical is not None
                or not isinstance(fact, _ChildRuntimeLaunchAbortedFact)
                or fact.claimed_fact_sha256 != canonical_sha256(claimed)
            ):
                raise ChildRuntimeCorruptionError(
                    "Child launch abort lacks its exact unstarted claim"
                )
            launch_aborted = fact
        elif event_type == _PHYSICAL_STARTED_EVENT:
            if (
                claimed is None
                or launch_aborted is not None
                or physical is not None
                or not isinstance(fact, _ChildRuntimePhysicalStartFact)
                or fact.claimed_fact_sha256 != canonical_sha256(claimed)
            ):
                raise ChildRuntimeCorruptionError(
                    "Child physical start lacks its exact claim"
                )
            physical = fact
        elif event_type == _LEASED_EVENT:
            if (
                claimed is None
                or physical is None
                or lease is not None
                or not isinstance(fact, _ChildRuntimeLeaseFact)
                or fact.claimed_fact_sha256 != canonical_sha256(claimed)
                or fact.physical_start_fact_sha256 != canonical_sha256(physical)
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime lease lacks its physical start"
                )
            lease = fact
        elif event_type == _TERMINAL_EVENT:
            if (
                claimed is None
                or physical is None
                or lease is None
                or terminal is not None
                or not isinstance(fact, _ChildRuntimeTerminalFact)
                or fact.claimed_fact_sha256 != canonical_sha256(claimed)
                or fact.physical_start_fact_sha256 != canonical_sha256(physical)
                or fact.report.runtime_session_id != lease.lease.session_id
                or fact.report.child_identity != lease.lease.child_identity
            ):
                raise ChildRuntimeCorruptionError(
                    "Child terminal fact lacks its exact runtime lease"
                )
            terminal = fact
        elif event_type == _TURN_RECORDED_EVENT:
            if not isinstance(fact, _ChildRuntimeTurnFact):
                raise ChildRuntimeCorruptionError(
                    "Child runtime turn fact has an invalid type"
                )
            if any(
                item.transcript.turn_index == fact.transcript.turn_index
                for item in turns
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime turn fact was duplicated"
                )
            if turns and fact.transcript.turn_index != turns[-1].transcript.turn_index + 1:
                raise ChildRuntimeCorruptionError(
                    "Child runtime turn fact sequence is not contiguous"
                )
            if fact.transcript.turn_index == 0 and state.claimed is None:
                raise ChildRuntimeCorruptionError(
                    "Child runtime turn lacks its initial claim"
                )
            if fact.turn is not None and fact.turn.action is ChildTurnAction.TOOL_CALL:
                intent = next(
                    (
                        item
                        for item in tool_intents
                        if item.intent.turn_index == fact.transcript.turn_index
                    ),
                    None,
                )
                result = next(
                    (
                        item
                        for item in tool_results
                        if item.turn_index == fact.transcript.turn_index
                    ),
                    None,
                )
                unauthorized = (
                    intent is None
                    and result is None
                    and fact.turn.tool_call is not None
                    and claimed is not None
                    and fact.turn.tool_call.tool_ref
                    not in claimed.launch_request.context.capability_subset
                    and isinstance(fact.transcript.tool_result, Mapping)
                    and fact.transcript.tool_result.get("error_code")
                    == "child_tool_not_authorized"
                )
                if (
                    not unauthorized
                    and (
                        intent is None
                        or result is None
                        or fact.turn.tool_call != intent.intent.call
                        or fact.transcript.tool_result != result.model_result
                    )
                ):
                    raise ChildRuntimeCorruptionError(
                        "Child tool turn lacks its durable B08 intent and result"
                    )
            turns = (*turns, fact)
        elif event_type == _TOOL_INTENT_RECORDED_EVENT:
            if (
                not isinstance(fact, _ChildRuntimeToolIntentFact)
                or claimed is None
                or terminal is not None
                or any(
                    item.intent.turn_index == fact.intent.turn_index
                    or item.intent.attempt_ref == fact.intent.attempt_ref
                    for item in tool_intents
                )
                or any(
                    item.transcript.turn_index == fact.intent.turn_index
                    for item in turns
                )
                or fact.intent.child_identity
                != claimed.launch_request.context.child_identity
                or fact.intent.capability_subset
                != tuple(sorted(claimed.launch_request.context.capability_subset))
                or fact.intent.input_artifacts
                != claimed.launch_request.context.input_artifacts
            ):
                raise ChildRuntimeCorruptionError(
                    "Child tool intent is duplicated or outside an active turn"
                )
            tool_intents = (*tool_intents, fact)
        elif event_type == _TOOL_RESULT_RECORDED_EVENT:
            if (
                not isinstance(fact, _ChildRuntimeToolResultFact)
                or terminal is not None
                or any(
                    item.turn_index == fact.turn_index
                    or item.attempt_ref == fact.attempt_ref
                    for item in tool_results
                )
            ):
                raise ChildRuntimeCorruptionError(
                    "Child tool result is duplicated or outside an active runtime"
                )
            intent = next(
                (
                    item.intent
                    for item in tool_intents
                    if item.intent.turn_index == fact.turn_index
                ),
                None,
            )
            if intent is None or intent.attempt_ref != fact.attempt_ref:
                raise ChildRuntimeCorruptionError(
                    "Child tool result lacks its exact durable intent"
                )
            tool_results = (*tool_results, fact)
        elif event_type == _COMPACTION_RECORDED_EVENT:
            if (
                not isinstance(fact, _ChildRuntimeCompactionFact)
                or not turns
                or fact.source_turn_index != turns[-1].transcript.turn_index
                or (turns[-1].next_request_kind or "turn") != "compaction"
                or turns[-1].next_request_sha256 != fact.source_request_sha256
                or any(
                    item.checkpoint_index == fact.checkpoint_index
                    or item.source_turn_index == fact.source_turn_index
                    for item in compactions
                )
                or fact.checkpoint_index != len(compactions) + 1
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime compaction fact chain is invalid"
                )
            compactions = (*compactions, fact)
        elif event_type == _OBSERVED_EVENT:
            if not isinstance(fact, _ChildRuntimeObservationFact) or any(
                item.observation.observation_receipt_ref
                == fact.observation.observation_receipt_ref
                for item in observations
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime observation was duplicated"
                )
            observations = (*observations, fact)
        elif event_type == _CANCELLED_EVENT:
            if not isinstance(fact, _ChildRuntimeCancelFact) or any(
                item.receipt.cancel_receipt_ref == fact.receipt.cancel_receipt_ref
                for item in cancellations
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime cancellation was duplicated"
                )
            cancellations = (*cancellations, fact)
        elif event_type == _CLEANED_EVENT:
            if (
                not isinstance(fact, _ChildRuntimeCleanupFact)
                or (
                    fact.receipt.generation == 0
                    and launch_aborted is None
                )
                or (
                    fact.receipt.generation != 0
                    and fact.receipt.generation != state.identity.generation
                )
                or fact.attempt != len(cleanups) + 1
                or any(
                    item.receipt.cleanup_receipt_ref
                    == fact.receipt.cleanup_receipt_ref
                    for item in cleanups
                )
            ):
                raise ChildRuntimeCorruptionError(
                    "Child runtime cleanup attempt chain is invalid"
                )
            cleanups = (*cleanups, fact)
        else:  # pragma: no cover - registry guarded
            raise ChildRuntimeCorruptionError("unknown Child runtime fact")
        return _ChildRuntimeState(
            identity=state.identity,
            claimed=claimed,
            launch_aborted=launch_aborted,
            physical_start=physical,
            lease=lease,
            terminal=terminal,
            turns=turns,
            tool_intents=tool_intents,
            tool_results=tool_results,
            compactions=compactions,
            observations=observations,
            cancellations=cancellations,
            cleanups=cleanups,
        )

    def append_fenced(
        self,
        identity: _ChildRuntimeIdentity,
        *,
        event_type: str,
        fact: WorkbenchV2Contract,
        occurred_at_unix_ms: int,
        idempotency_suffix: str,
        artifact_refs: tuple[ArtifactRef, ...] = (),
    ) -> _ChildRuntimeState:
        ledger = self._ledger(identity)
        try:
            transactions = ledger.read_transactions()
        except StoreError as exc:
            raise ChildRuntimeCorruptionError(
                "Child runtime ledger cannot be recovered"
            ) from exc
        state = self._cached_state(identity, transactions)
        existing: WorkbenchV2Contract | None = None
        if event_type == _CLAIMED_EVENT:
            existing = state.claimed
        elif event_type == _LAUNCH_ABORTED_EVENT:
            existing = state.launch_aborted
        elif event_type == _PHYSICAL_STARTED_EVENT:
            existing = state.physical_start
        elif event_type == _LEASED_EVENT:
            existing = state.lease
        elif event_type == _TERMINAL_EVENT:
            existing = state.terminal
        elif event_type == _TURN_RECORDED_EVENT and isinstance(
            fact, _ChildRuntimeTurnFact
        ):
            existing = next(
                (
                    item
                    for item in state.turns
                    if item.transcript.turn_index == fact.transcript.turn_index
                ),
                None,
            )
        elif event_type == _TOOL_INTENT_RECORDED_EVENT and isinstance(
            fact, _ChildRuntimeToolIntentFact
        ):
            existing = next(
                (
                    item
                    for item in state.tool_intents
                    if item.intent.turn_index == fact.intent.turn_index
                ),
                None,
            )
        elif event_type == _TOOL_RESULT_RECORDED_EVENT and isinstance(
            fact, _ChildRuntimeToolResultFact
        ):
            existing = next(
                (
                    item
                    for item in state.tool_results
                    if item.turn_index == fact.turn_index
                ),
                None,
            )
        elif event_type == _COMPACTION_RECORDED_EVENT and isinstance(
            fact, _ChildRuntimeCompactionFact
        ):
            existing = next(
                (
                    item
                    for item in state.compactions
                    if item.checkpoint_index == fact.checkpoint_index
                ),
                None,
            )
        elif event_type == _OBSERVED_EVENT and isinstance(
            fact, _ChildRuntimeObservationFact
        ):
            existing = next(
                (
                    item
                    for item in state.observations
                    if item.observation.observation_receipt_ref
                    == fact.observation.observation_receipt_ref
                ),
                None,
            )
        elif event_type == _CANCELLED_EVENT and isinstance(
            fact, _ChildRuntimeCancelFact
        ):
            existing = next(
                (
                    item
                    for item in state.cancellations
                    if item.receipt.cancel_receipt_ref
                    == fact.receipt.cancel_receipt_ref
                ),
                None,
            )
        elif event_type == _CLEANED_EVENT and isinstance(
            fact, _ChildRuntimeCleanupFact
        ):
            existing = next(
                (item for item in state.cleanups if item.attempt == fact.attempt),
                None,
            )
        if existing is not None:
            if existing != fact:
                raise ChildRuntimeConflictError(
                    "Child runtime fact was replayed with different content"
                )
            return state
        next_state = self._advance(state, event_type, fact)
        head = transactions[-1] if transactions else None
        sequence = head.sequence if head is not None else 0
        generation = head.generation if head is not None else 0
        event_id = (
            f"b08-child-runtime-{identity.identity_sha256[:36]}-"
            f"{idempotency_suffix}"
        )
        event = LedgerEvent.create(
            event_id=event_id,
            event_type=event_type,
            task_execution_id=identity.execution_id,
            payload=fact.model_dump(mode="json"),
            artifact_refs=artifact_refs,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        remember_domain_payload(event, lineage=type(fact), envelope=None, body=fact)
        try:
            committed = ledger.commit(
                (event,),
                expected_sequence=sequence,
                expected_generation=generation,
                new_generation=1 if generation == 0 else None,
                idempotency_key=event_id,
                committed_at_unix_ms=occurred_at_unix_ms,
            )
        except IdempotencyConflictError as exc:
            self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
            raise ChildRuntimeConflictError(
                "Child runtime idempotency binding changed"
            ) from exc
        except LedgerConflictError as exc:
            self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
            recovered = self._read_fenced(identity)
            return self._recover_exact(recovered, event_type, fact, exc)
        except (LedgerCorruptionError, StoreError) as exc:
            self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
            recovered = self._read_fenced(identity)
            return self._recover_exact(recovered, event_type, fact, exc)
        return self._cached_state(
            identity, (*transactions, committed), accepted_state=next_state,
        )

    @staticmethod
    def _recover_exact(
        state: _ChildRuntimeState,
        event_type: str,
        fact: WorkbenchV2Contract,
        error: Exception,
    ) -> _ChildRuntimeState:
        candidates: tuple[WorkbenchV2Contract, ...]
        if event_type == _CLAIMED_EVENT:
            candidates = () if state.claimed is None else (state.claimed,)
        elif event_type == _LAUNCH_ABORTED_EVENT:
            candidates = (
                () if state.launch_aborted is None else (state.launch_aborted,)
            )
        elif event_type == _PHYSICAL_STARTED_EVENT:
            candidates = (
                () if state.physical_start is None else (state.physical_start,)
            )
        elif event_type == _LEASED_EVENT:
            candidates = () if state.lease is None else (state.lease,)
        elif event_type == _TERMINAL_EVENT:
            candidates = () if state.terminal is None else (state.terminal,)
        elif event_type == _TURN_RECORDED_EVENT:
            candidates = state.turns
        elif event_type == _TOOL_INTENT_RECORDED_EVENT:
            candidates = state.tool_intents
        elif event_type == _TOOL_RESULT_RECORDED_EVENT:
            candidates = state.tool_results
        elif event_type == _COMPACTION_RECORDED_EVENT:
            candidates = state.compactions
        elif event_type == _OBSERVED_EVENT:
            candidates = state.observations
        elif event_type == _CANCELLED_EVENT:
            candidates = state.cancellations
        else:
            candidates = state.cleanups
        if fact in candidates:
            return state
        if isinstance(error, LedgerConflictError):
            raise ChildRuntimeConflictError(
                "Child runtime writer lost its durable fence"
            ) from error
        raise ChildRuntimeCorruptionError(
            "Child runtime fact could not be committed"
        ) from error


def read_known_child_runtime_transcript_index(
    *,
    task_store: TaskExecutionStore,
    assignment: ChildAssignment,
    generation: int,
) -> _ChildRuntimeTranscriptIndex | None:
    """Index one assignment-bound B08 ledger without creating or repairing it."""

    if (
        type(assignment) is not ChildAssignment
        or assignment.task_execution_id == ""
        or type(generation) is not int
        or generation < 1
        or generation > assignment.current_generation
    ):
        raise ChildRuntimeBindingError(
            "Child transcript requires a current assignment generation"
        )
    identity = _owned_child_runtime_identity(
        task_store,
        execution_id=assignment.task_execution_id,
        assignment_id=assignment.assignment_id,
        generation=generation,
    )
    root = task_store.data_root / "v2_child_runtime"
    executions_root = root / "executions"
    execution_root = executions_root / identity.identity_sha256
    ledger = ImmutableJsonLedger(
        execution_root,
        ledger_id=f"b08-child-runtime:{identity.identity_sha256}",
        ledger_kind=_RUNTIME_LEDGER_KIND,
        writer_lock_path=root / ".locks" / f"{identity.identity_sha256}.lock",
        trusted_runtime_root=task_store.data_root,
    )
    transactions = ledger._try_live_transactions()
    if transactions is None:
        try:
            execution_root.lstat()
        except FileNotFoundError:
            return None
        with _PinnedDirectoryAuthority(
            (root, executions_root, execution_root, ledger.ledger_root),
            create=False,
        ) as paths:
            report, transactions = ledger._recover_readonly(
                ledger_authority=paths,
            )
            if report.quarantined_tail_files:
                raise ChildRuntimeCorruptionError(
                    "Child transcript found an invalid ledger tail"
                )

    claimed: _ChildRuntimeClaimedFact | None = None
    for transaction in transactions:
        if (
            transaction.ledger_kind != _RUNTIME_LEDGER_KIND
            or len(transaction.events) != 1
        ):
            raise ChildRuntimeCorruptionError(
                "Child transcript transaction shape is invalid"
            )
        event = transaction.events[0]
        if (
            event.event_type not in _RUNTIME_FACT_TYPES
            or event.task_execution_id != assignment.task_execution_id
        ):
            raise ChildRuntimeCorruptionError(
                "Child transcript contains a foreign event"
            )
        payload_identity = event.payload.get("identity")
        if not isinstance(payload_identity, Mapping):
            raise ChildRuntimeCorruptionError(
                "Child transcript event identity is invalid"
            )
        try:
            fact_identity = _ChildRuntimeIdentity.model_validate(
                dict(payload_identity)
            )
        except ValueError as error:
            raise ChildRuntimeCorruptionError(
                "Child transcript event identity is invalid"
            ) from error
        if fact_identity != identity:
            raise ChildRuntimeCorruptionError(
                "Child transcript event belongs to another runtime"
            )
        if event.event_type == _CLAIMED_EVENT:
            if claimed is not None:
                raise ChildRuntimeCorruptionError(
                    "Child transcript contains multiple runtime claims"
                )
            try:
                claimed = projection_event_value(_ChildRuntimeClaimedFact, event)
            except ValueError as error:
                raise ChildRuntimeCorruptionError(
                    "Child transcript claim is invalid"
                ) from error

    if claimed is None:
        raise ChildRuntimeCorruptionError("Child transcript lacks its runtime claim")
    context = claimed.launch_request.context
    if (
        context.task_execution_id != assignment.task_execution_id
        or context.assignment_id != assignment.assignment_id
        or context.parent_main_agent != assignment.parent_main_agent.as_ref()
        or context.child_identity != assignment.child_identity
        or claimed.launch_request.generation != generation
        or context.model_option_ref != assignment.model_option_ref
        or claimed.route_registration.private_route_fingerprint
        != assignment.private_route_fingerprint
        or canonical_sha256(list(sorted(context.capability_subset)))
        != assignment.capability_subset_sha256
    ):
        raise ChildRuntimeCorruptionError(
            "Child transcript claim conflicts with its assignment"
        )
    return _ChildRuntimeTranscriptIndex(
        identity=identity,
        transactions=transactions,
    )


def hydrate_known_child_runtime_transcript(
    *,
    index: _ChildRuntimeTranscriptIndex,
    assignment: ChildAssignment,
) -> _ChildRuntimeState:
    """Validate the complete B08 chain only when a page needs its body."""

    if (
        type(index) is not _ChildRuntimeTranscriptIndex
        or type(assignment) is not ChildAssignment
        or index.identity.execution_id != assignment.task_execution_id
        or index.identity.assignment_id != assignment.assignment_id
        or index.identity.generation > assignment.current_generation
    ):
        raise ChildRuntimeBindingError(
            "Child transcript hydration belongs to another assignment"
        )
    state = _ChildRuntimeStore._fold_transactions(
        index.identity,
        index.transactions,
    )
    if state.claimed is None:
        raise ChildRuntimeCorruptionError("Child transcript lacks its runtime claim")
    context = state.claimed.launch_request.context
    if (
        context.parent_main_agent != assignment.parent_main_agent.as_ref()
        or context.child_identity != assignment.child_identity
    ):
        raise ChildRuntimeCorruptionError(
            "Child transcript changed assignment identity during hydration"
        )
    return state


def _fact_values(values: Mapping[str, object]) -> dict[str, JsonValue]:
    return {
        key: (
            value.model_dump(mode="json")
            if isinstance(value, WorkbenchV2Contract)
            else value
        )
        for key, value in values.items()
    }


def _create_fact(model_type, values: dict[str, object]):
    return model_type(
        **values,
        fact_sha256=canonical_sha256(_fact_values(values)),
    )


def _normalized_key_parts(value: str) -> set[str]:
    snake = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", value)
    normalized = "".join(
        character if character.isalnum() else "_" for character in snake
    )
    parts = tuple(part for part in normalized.lower().split("_") if part)
    return {*parts, "_".join(parts)} if parts else set()


def _contains_private_material(value: object) -> bool:
    if isinstance(value, Mapping):
        for key, nested in value.items():
            if not isinstance(key, str):
                return True
            if _normalized_key_parts(key) & _PRIVATE_RESULT_KEY_PARTS:
                return True
            if _contains_private_material(nested):
                return True
        return False
    if isinstance(value, (list, tuple)):
        return any(_contains_private_material(item) for item in value)
    return False


def _canonical_provider_output(value: object) -> dict[str, object] | None:
    if (
        not isinstance(value, Mapping)
        or "data" not in value
        or set(value) - {"data", "artifacts", "usage"}
    ):
        return None
    artifacts = value.get("artifacts", [])
    data = value.get("data")
    if artifacts not in (None, []) or not isinstance(data, Mapping):
        return None
    safe_data: dict[str, object] = {}
    for key in (
        "text",
        "content",
        "message",
        "result",
        "action",
        "tool_call",
        "tool",
        "error",
    ):
        candidate = data.get(key)
        if candidate is None or _contains_private_material(candidate):
            continue
        try:
            canonical_json_bytes(candidate)
        except (TypeError, ValueError):
            continue
        safe_data[key] = candidate
    if not safe_data:
        return None
    for key in ("finish_reason", "status"):
        candidate = data.get(key)
        if key in data and (
            candidate is None or isinstance(candidate, (str, int, bool))
        ):
            safe_data[key] = candidate
    return {"data": safe_data}


def _safe_error_code(value: object) -> str:
    if isinstance(value, Mapping):
        code = value.get("code")
        if (
            isinstance(code, str)
            and 1 <= len(code) <= 192
            and re.fullmatch(REFERENCE_PATTERN, code) is not None
        ):
            return code
    return "child_provider_execution_failed"


def _conclusion(
    provider_output: Mapping[str, object] | None,
    *,
    failed: bool,
    failure_code: str | None = None,
) -> str:
    if provider_output is not None:
        data = provider_output.get("data")
        candidates: tuple[object, ...]
        if isinstance(data, Mapping):
            candidates = tuple(
                data.get(key) for key in ("text", "content", "message", "result")
            )
        else:
            candidates = (data,)
        for candidate in candidates:
            if isinstance(candidate, str) and candidate.strip():
                cleaned = " ".join(candidate.split())
                return cleaned[:32_768]
    if failed and failure_code == _PROVIDER_CONTEXT_LENGTH_UNSUPPORTED:
        return _PROVIDER_CONTEXT_LENGTH_GUIDANCE
    return (
        "Child execution failed with a canonical runtime receipt."
        if failed
        else "Child execution completed; inspect the canonical result artifact."
    )


def _child_meter_free_payload(value: object) -> object:
    """Account for logical products, never their recursive accounting wrapper."""
    if isinstance(value, WorkbenchV2Contract):
        value = value.model_dump(mode="json")
    if isinstance(value, Mapping):
        return {
            key: _child_meter_free_payload(item)
            for key, item in value.items()
            if key not in {
                "measured_usage", "measurement_method_ref",
                "budget_consumed", "budget_refunded",
            }
        }
    if isinstance(value, (tuple, list)):
        return [_child_meter_free_payload(item) for item in value]
    return value


class _WorkbenchChildRuntimeBase:
    """Durable B08 owner over one dedicated retained WorkbenchRuntime."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        runtime: WorkbenchRuntime,
        route_registry: ManagedChildRuntimeRouteRegistry,
        current_time_authority: ChildCurrentTimeAuthorityPort,
        artifact_authority: ChildArtifactAuthorityPort,
        _production_lifecycle: LifecycleController,
        _production_composition_capability: object,
        _production_kernel: object,
    ) -> None:
        if (
            type(task_store) is not TaskExecutionStore
            or type(runtime) is not WorkbenchRuntime
            or type(route_registry) is not ManagedChildRuntimeRouteRegistry
            or route_registry._runtime is not runtime
            or getattr(runtime, "_execution_coordinator", object()) is not None
            or artifact_authority.task_store is not task_store
            or artifact_authority.data_root != task_store.data_root
        ):
            raise ChildRuntimeBindingError(
                "Child runtime dependencies do not form one exact retained runtime"
            )
        try:
            _production_lifecycle._validate_child_controller_composition_capability(
                _production_composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise ChildRuntimeBindingError(
                "Child runtime lacks its production composition capability"
            ) from exc
        if (
            _production_lifecycle.task_store is not task_store
            or not getattr(_production_composition_capability, "_production", False)
            or runtime.health().get("running") is not True
        ):
            raise ChildRuntimeBindingError(
                "Child runtime requires the live canonical production root"
            )
        existing_owner = getattr(runtime, "_v2_child_runtime_owner", None)
        if existing_owner is not None:
            raise ChildRuntimeBindingError(
                "retained WorkbenchRuntime already has an execution owner"
            )
        self.data_root = task_store.data_root
        self.task_store = task_store
        self._runtime = runtime
        self._routes = route_registry
        self._time = current_time_authority
        self._artifacts = artifact_authority
        self._lifecycle = _production_lifecycle
        self._capability = _production_composition_capability
        self._production_kernel = _production_kernel
        provider_host = getattr(_production_kernel, "_provider_runtime_host", None)
        input_materializer = getattr(
            provider_host, "_managed_input_materializer", None
        )
        if type(input_materializer) is not ManagedProviderInputMaterializer:
            raise ChildRuntimeBindingError(
                "Child runtime lacks the managed provider input materializer"
            )
        self._input_materializer = input_materializer
        self._tool_executor: ChildToolExecutionPort | None = None
        self._runtime_ingress_bound = False
        self._runtime_submit_scope = threading.local()
        self._store = _ChildRuntimeStore(task_store)

    def _bind_shared_runtime_ingress(self) -> None:
        if self._runtime_ingress_bound:
            raise ChildRuntimeBindingError("Child runtime ingress is already bound")
        if getattr(self._runtime, "_v2_child_runtime_owner", None) is not None:
            raise ChildRuntimeBindingError("Child runtime ownership marker changed")
        _bind_v2_owned_runtime_executor(
            self._runtime,
            self._production_kernel,
            self,
            "child",
        )
        self._runtime._v2_child_runtime_owner = _RUNTIME_OWNER
        self._runtime_ingress_bound = True

    def _bind_child_tool_executor(self, executor: ChildToolExecutionPort) -> None:
        if self._tool_executor is not None or not callable(
            getattr(executor, "execute", None)
        ):
            raise ChildRuntimeBindingError(
                "Child tool execution requires one production B09 adapter"
            )
        self._tool_executor = executor

    def child_tool_intent_for_task(
        self,
        execution_id: str,
        attempt_ref: str,
    ) -> ChildToolIntent | None:
        view = self._lifecycle.read_lifecycle_view(execution_id)
        matches: list[ChildToolIntent] = []
        for assignment in view.child_assignments:
            for generation in range(1, assignment.current_generation + 1):
                identity = self._identity(
                    task_execution_id=execution_id,
                    assignment_id=assignment.assignment_id,
                    expected_generation=generation,
                )
                try:
                    state = self._store._read_fenced(identity)
                except (ChildRuntimeConflictError, ChildRuntimeCorruptionError):
                    continue
                matches.extend(
                    item.intent
                    for item in state.tool_intents
                    if item.intent.attempt_ref == attempt_ref
                )
        return matches[0] if len(matches) == 1 else None

    def verify_child_tool_effect_start(self, request, context) -> bool:
        try:
            intent = self.child_tool_intent_for_task(
                request.task_execution_id,
                request.intent_ref,
            )
            view = context.lifecycle_view
            if intent is None:
                return False
            assignment = next(
                item for item in view.child_assignments
                if item.assignment_id == intent.assignment_id
            )
            session = view.current_session
            return bool(
                request.kind == "tool"
                and view.task_execution.lifecycle_state.value == "active"
                and request.expected_head_sequence == context.head_sequence
                and request.expected_head_transaction_sha256
                == context.head_transaction_sha256
                and request.expected_generation == context.generation
                and request.expected_generation == intent.task_generation
                and request.subject_ref == intent.step_id
                and request.intent_ref == intent.attempt_ref
                and request.idempotency_key == intent.attempt_ref
                and request.intent_sha256 == canonical_sha256(intent)
                and request.artifact_refs == intent.input_artifacts
                and assignment.child_identity == intent.child_identity
                and assignment.current_generation == intent.runtime_generation
                and assignment.work_disposition is ChildWorkDisposition.RUNNING
                and session is not None
                and request.lease_fence.session_id == session.session_id
                and request.lease_fence.lease_id == session.lease_id
            )
        except (AttributeError, StopIteration, TypeError, ValueError):
            return False

    def _runtime_call(
        self,
        operation: str,
        *args: object,
        submit_identity: _ChildRuntimeIdentity | None = None,
    ):
        if not self._runtime_ingress_bound:
            raise ChildRuntimeBindingError("Child runtime ingress is dormant")
        if submit_identity is not None:
            if operation != "submit" or len(args) != 1 or not isinstance(args[0], JobRequest):
                raise ChildRuntimeBindingError("Child runtime submit scope is invalid")
            self._runtime_submit_scope.value = (
                submit_identity,
                canonical_sha256(args[0]),
            )
        try:
            return _invoke_v2_owned_runtime(
                self._runtime,
                self,
                "child",
                operation,
                *args,
            )
        finally:
            if submit_identity is not None:
                del self._runtime_submit_scope.value

    def _consume_runtime_terminal(self, request: JobRequest) -> None:
        self._runtime_call(
            "consume_terminal",
            request.job_id,
            request.step_id,
        )

    def _release_runtime_session(self, job_id: str) -> bool:
        record_timeline_event(
            "child.session-release-begin",
            caller="child",
            outcome="started",
            critical=True,
        )
        try:
            released = self._runtime_call("release_session", job_id)
        except Exception:
            record_timeline_event(
                "child.session-release-end",
                caller="child",
                outcome="failed",
                block_reason_code="runtime-release-error",
                critical=True,
            )
            raise
        confirmed = bool(
            isinstance(released, Mapping)
            and released.get("released") is True
        )
        record_timeline_event(
            "child.session-release-end",
            caller="child",
            outcome="released" if confirmed else "not-released",
            critical=True,
        )
        return confirmed

    def _consume_terminal_from_state(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
    ) -> None:
        if state.claimed is None or state.physical_start is None:
            return
        if state.turns and (
            state.turns[-1].next_job_id is None
            or state.turns[-1].next_job_step_id is None
        ):
            transcript = state.turns[-1].transcript
            self._runtime_call(
                "consume_terminal",
                transcript.request_job_id,
                transcript.request_step_id,
            )
            return
        request, _turn_index, _request_kind = self._current_request(
            identity=identity,
            state=state,
        )
        self._consume_runtime_terminal(request)

    def _consume_durable_session_terminals(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
    ) -> None:
        """Consume every transport whose result is already durable for a Child."""

        keys: list[tuple[str, str]] = []
        if state.claimed is not None and state.physical_start is not None:
            request, _turn_index, _request_kind = self._current_request(
                identity=identity,
                state=state,
            )
            keys.append((request.job_id, request.step_id))
        keys.extend(
            (
                turn.transcript.request_job_id,
                turn.transcript.request_step_id,
            )
            for turn in state.turns
        )
        keys.extend(
            self._compaction_job_ids(identity, compaction.checkpoint_index)
            for compaction in state.compactions
        )
        for job_id, step_id in dict.fromkeys(keys):
            self._runtime_call("consume_terminal", job_id, step_id)

    def _wait_for_runtime_terminal(
        self,
        *,
        job_id: str,
        step_id: str,
        initial: Mapping[str, object],
    ) -> Mapping[str, object]:
        """Bound one cancel drain; an unfinished transport remains retryable."""

        payload = initial
        wait_seconds = max(
            0.1,
            min(
                5.0,
                float(self._runtime._runtime_config.request_timeout_seconds),
            ),
        )
        deadline = time.monotonic() + wait_seconds
        while payload.get("state") not in {"succeeded", "failed", "cancelled"}:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return payload
            threading.Event().wait(min(0.02, remaining))
            try:
                payload = self._runtime_call("poll", job_id, step_id)
            except Exception:
                return payload
        return payload

    def _runtime_submit_scope_is_consumed(self, *, request: JobRequest) -> bool:
        scope = getattr(self._runtime_submit_scope, "value", None)
        if not isinstance(scope, tuple) or len(scope) != 2:
            return False
        identity, request_sha256 = scope
        if type(identity) is not _ChildRuntimeIdentity:
            return False
        state = self._store._read_fenced(identity)
        claimed = state.claimed
        if (
            claimed is None
            or state.physical_start is None
            or request_sha256 != canonical_sha256(request)
        ):
            return False
        if (
            claimed.job_id == request.job_id
            and claimed.job_step_id == request.step_id
            and claimed.job_request_sha256 == request_sha256
        ):
            return True
        return any(
            turn.next_job_id == request.job_id
            and turn.next_job_step_id == request.step_id
            and turn.next_request_sha256 == request_sha256
            for turn in state.turns
        ) or any(
            compaction.next_job_id == request.job_id
            and compaction.next_job_step_id == request.step_id
            and compaction.next_request_sha256 == request_sha256
            for compaction in state.compactions
        )

    def _assert_binding(self) -> None:
        try:
            self._lifecycle._validate_child_controller_composition_capability(
                self._capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise ChildRuntimeBindingError(
                "Child runtime production authority changed"
            ) from exc
        if (
            self._lifecycle.task_store is not self.task_store
            or self.task_store.data_root != self.data_root
            or self._routes._runtime is not self._runtime
            or getattr(self._runtime, "_execution_coordinator", object()) is not None
            or getattr(self._runtime, "_v2_child_runtime_owner", None)
            is not _RUNTIME_OWNER
            or not self._runtime_ingress_bound
            or self._tool_executor is None
            or not callable(getattr(self._tool_executor, "execute", None))
            or not _v2_owned_runtime_owner_is_exact(
                self._runtime,
                self._production_kernel,
                self,
                "child",
            )
            or self._runtime.health().get("running") is not True
            or not getattr(self._capability, "_production", False)
        ):
            raise ChildRuntimeBindingError("Child runtime binding drifted")

    def _rollback_kernel_claim(self) -> None:
        """Release the unpublished Child view after failed kernel activation."""

        kernel = self._production_kernel
        staging = getattr(kernel, "_child_runtime_staging", None)
        if (
            not callable(getattr(kernel, "_activation_is_open", None))
            or not kernel._activation_is_open()
            or getattr(kernel, "_child_runtime", None) is not self._runtime
            or type(staging) is not dict
            or staging.get("raw_runtime_port") is not self
        ):
            raise ChildRuntimeConflictError(
                "Child runtime claim can only roll back with its unpublished kernel"
            )
        broker_bound = _v2_owned_runtime_owner_is_exact(
            self._runtime,
            self._production_kernel,
            self,
            "child",
        )
        owner_marker = getattr(self._runtime, "_v2_child_runtime_owner", None)
        if owner_marker is not None and owner_marker is not _RUNTIME_OWNER:
            raise ChildRuntimeConflictError("Child runtime claim changed")
        if broker_bound:
            if owner_marker is not _RUNTIME_OWNER:
                raise ChildRuntimeConflictError("Child runtime claim changed")
            self._runtime._release_v2_child_execution(
                self._production_kernel,
                self,
            )
            self._runtime_ingress_bound = False
            self._runtime._v2_child_runtime_owner = None
        elif self._runtime_ingress_bound or owner_marker is _RUNTIME_OWNER:
            raise ChildRuntimeConflictError("Child runtime claim changed")
        self._tool_executor = None

    def _retire_kernel_claim(
        self,
        *,
        retirement_capability: object,
    ) -> None:
        """Sever the Child ingress after the shared runtime claim was retired."""

        validate = getattr(
            self._production_kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ChildRuntimeConflictError(
                "Child runtime retirement lacks kernel authority"
            )
        validate(retirement_capability, component="child")
        if (
            not _v2_owned_runtime_is_unclaimed(self._runtime)
            or not self._runtime_ingress_bound
            or getattr(self._runtime, "_v2_child_runtime_owner", None)
            is not _RUNTIME_OWNER
        ):
            raise ChildRuntimeConflictError(
                "Child runtime retirement lost its exact ingress"
            )
        self._runtime_ingress_bound = False
        self._runtime._v2_child_runtime_owner = None
        self._tool_executor = None

    def _identity(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> _ChildRuntimeIdentity:
        return _owned_child_runtime_identity(
            self.task_store,
            execution_id=task_execution_id,
            assignment_id=assignment_id,
            generation=expected_generation,
        )

    @staticmethod
    def _job_ids(identity: _ChildRuntimeIdentity) -> tuple[str, str]:
        return (
            f"b08-child-{identity.identity_sha256[:48]}",
            f"generation-{identity.generation}",
        )

    @staticmethod
    def _turn_job_ids(
        identity: _ChildRuntimeIdentity,
        turn_index: int,
    ) -> tuple[str, str]:
        if turn_index < 1:
            raise ChildRuntimeConflictError("Child continuation turn index is invalid")
        return (
            f"b08-child-{identity.identity_sha256[:48]}",
            f"turn-{turn_index}",
        )

    @staticmethod
    def _compaction_job_ids(
        identity: _ChildRuntimeIdentity,
        checkpoint_index: int,
    ) -> tuple[str, str]:
        if checkpoint_index < 1:
            raise ChildRuntimeConflictError("Child compaction checkpoint is invalid")
        return (
            f"b08-child-{identity.identity_sha256[:48]}",
            f"compaction-{checkpoint_index}",
        )

    @staticmethod
    def _session_id(identity: _ChildRuntimeIdentity) -> str:
        return f"child-session-{identity.identity_sha256[:48]}"

    @staticmethod
    def _launch_receipt_ref(identity: _ChildRuntimeIdentity) -> str:
        return f"child-launch-{identity.identity_sha256[:48]}"

    def _job_request(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        launch: ChildRuntimeLaunchRequest,
        route: ChildRuntimeRouteRegistration,
    ) -> JobRequest:
        if (
            self._identity(
                task_execution_id=launch.context.task_execution_id,
                assignment_id=launch.context.assignment_id,
                expected_generation=launch.generation,
            ) != identity
            or self._routes.resolve(launch.context.model_option_ref) != route
        ):
            raise ChildRuntimeBindingError("Child request is not bound to its frozen route")
        job_id, step_id = self._job_ids(identity)
        # This is an internal Workbench-issued request.  ``JobRequest``'s
        # public caller validator rejects tool-control keys, while the
        # explicit nulls below are intentionally needed to clear inherited
        # provider defaults at the transport boundary.
        model_input, media_capabilities = self._model_input_with_media(
            execution_id=identity.execution_id,
            input_artifacts=launch.context.input_artifacts,
            input_payload=self._checked_model_input(
                delegated_objective=launch.context.delegated_objective,
                completion_contract=launch.context.completion_contract,
                input_artifacts=launch.context.input_artifacts,
                tools=(
                    launch.context.input_envelope.tools
                    if launch.context.input_envelope is not None
                    else ()
                ),
                effective_input_limit_tokens=(
                    launch.context.input_envelope.context_limit.effective_input_limit_tokens
                    if launch.context.input_envelope is not None
                    else None
                ),
            ),
        )
        request = JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=route.channel_id,
            model_id=route.model_id,
            definition_fingerprint=route.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=list(media_capabilities),
            input=model_input,
            # Child CHAT requests must clear provider-native defaults.  The
            # Workbench owns its protocol; it does not ask a provider to
            # enforce response formatting or an output budget.
            parameters={
                "response_format": None,
                "tools": None,
                "tool_choice": None,
            },
        )
        state = self._store._read_fenced(identity)
        if state.claimed is not None and (
            state.claimed.launch_request != launch
            or state.claimed.route_registration != route
        ):
            raise ChildRuntimeConflictError("Child request lost its frozen claim")
        if (
            state.claimed is not None
            and canonical_sha256(request) != state.claimed.job_request_sha256
        ):
            raise ChildRuntimeConflictError("Child request changed after its claim")
        return request

    def _continuation_job_request(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        launch: ChildRuntimeLaunchRequest,
        route: ChildRuntimeRouteRegistration,
        turn_index: int,
        input_payload: dict[str, JsonValue],
    ) -> JobRequest:
        """Build the next ordinary CHAT request from the durable transcript."""

        if (
            self._identity(
                task_execution_id=launch.context.task_execution_id,
                assignment_id=launch.context.assignment_id,
                expected_generation=launch.generation,
            )
            != identity
            or self._routes.resolve(launch.context.model_option_ref) != route
        ):
            raise ChildRuntimeBindingError(
                "Child continuation request is not bound to its frozen route"
            )
        limit = (
            launch.context.input_envelope.context_limit.effective_input_limit_tokens
            if launch.context.input_envelope is not None
            else None
        )
        if limit is not None:
            estimated = estimate_provider_neutral_context_tokens_from_size(
                len(canonical_json_bytes(input_payload))
            )
            if estimated > limit:
                raise ChildContextTooLargeError(
                    estimated_tokens=estimated,
                    effective_input_limit_tokens=limit,
                )
        try:
            normalized_input = json.loads(canonical_json_bytes(input_payload))
        except (TypeError, ValueError) as error:
            raise ChildRuntimeCorruptionError(
                "Child continuation input is not canonical JSON"
            ) from error
        model_input, media_capabilities = self._model_input_with_media(
            execution_id=identity.execution_id,
            input_artifacts=launch.context.input_artifacts,
            input_payload=normalized_input,
        )
        job_id, step_id = self._turn_job_ids(identity, turn_index)
        request = JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=route.channel_id,
            model_id=route.model_id,
            definition_fingerprint=route.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=list(media_capabilities),
            input=model_input,
            parameters={
                "response_format": None,
                "tools": None,
                "tool_choice": None,
            },
        )
        state = self._store._read_fenced(identity)
        if state.claimed is None or state.claimed.launch_request != launch:
            raise ChildRuntimeConflictError(
                "Child continuation lost its frozen launch claim"
            )
        return request

    def _compaction_job_request(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        launch: ChildRuntimeLaunchRequest,
        route: ChildRuntimeRouteRegistration,
        checkpoint_index: int,
        source_input: dict[str, JsonValue],
    ) -> JobRequest:
        """Build the deterministic same-route CHAT that rewrites a rolling note."""

        if (
            self._identity(
                task_execution_id=launch.context.task_execution_id,
                assignment_id=launch.context.assignment_id,
                expected_generation=launch.generation,
            )
            != identity
            or self._routes.resolve(launch.context.model_option_ref) != route
        ):
            raise ChildRuntimeBindingError(
                "Child compaction request is not bound to its frozen route"
            )
        try:
            source_context = canonical_json_bytes(source_input).decode("utf-8")
        except (TypeError, ValueError, UnicodeDecodeError) as error:
            raise ChildRuntimeCorruptionError(
                "Child compaction source is not canonical UTF-8 JSON"
            ) from error
        job_id, step_id = self._compaction_job_ids(identity, checkpoint_index)
        return JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=route.channel_id,
            model_id=route.model_id,
            definition_fingerprint=route.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=[],
            input={
                "messages": [
                    {
                        "role": "system",
                        "content": _CHILD_ROLLING_COMPACTION_SYSTEM_INSTRUCTION,
                    },
                    {"role": "user", "content": source_context},
                ]
            },
            parameters={
                "response_format": None,
                "tools": None,
                "tool_choice": None,
            },
        )

    @staticmethod
    def _model_input(
        *, delegated_objective: str, completion_contract: AcceptanceContract,
        input_artifacts: tuple[ArtifactRef, ...],
        tools: tuple[ChildModelToolDescriptor, ...],
    ) -> dict[str, object]:
        child_payload = ChildModelInputPayload(
            delegated_objective=delegated_objective,
            completion_contract=completion_contract,
            input_artifacts=tuple(
                ChildModelArtifactHandle.from_artifact_ref(artifact)
                for artifact in input_artifacts
            ),
            tools=tools,
        )
        return build_child_assignment_messages(child_payload)

    @classmethod
    def _checked_model_input(
        cls,
        *,
        delegated_objective: str,
        completion_contract: AcceptanceContract,
        input_artifacts: tuple[ArtifactRef, ...],
        tools: tuple[ChildModelToolDescriptor, ...],
        effective_input_limit_tokens: int | None,
    ) -> dict[str, object]:
        values = {
            "delegated_objective": delegated_objective,
            "completion_contract": completion_contract,
            "input_artifacts": input_artifacts,
            "tools": tools,
        }
        full = cls._model_input(**values)
        if effective_input_limit_tokens is None:
            return full
        full_bytes = canonical_json_bytes(full)
        if (
            estimate_provider_neutral_context_tokens_from_size(len(full_bytes))
            <= effective_input_limit_tokens
        ):
            return full
        raise ChildContextTooLargeError(
            estimated_tokens=estimate_provider_neutral_context_tokens_from_size(
                len(full_bytes)
            ),
            effective_input_limit_tokens=effective_input_limit_tokens,
        )

    def _model_input_with_media(
        self,
        *,
        execution_id: str,
        input_artifacts: tuple[ArtifactRef, ...],
        input_payload: dict[str, object],
    ) -> tuple[dict[str, object], tuple[str, ...]]:
        media = self._input_materializer.materialize_task_artifacts(
            execution_id=execution_id,
            artifacts=input_artifacts,
            read_artifact=self.task_store.read_artifact,
        )
        if not media.asset_ids:
            return input_payload, ()
        try:
            normalized = json.loads(canonical_json_bytes(input_payload))
        except (TypeError, ValueError) as error:
            raise ChildRuntimeCorruptionError(
                "Child provider input is not canonical JSON"
            ) from error
        messages = normalized.get("messages") if isinstance(normalized, dict) else None
        if not isinstance(messages, list):
            raise ChildRuntimeCorruptionError("Child provider input has no messages")
        user_message = next(
            (
                message
                for message in messages
                if isinstance(message, dict) and message.get("role") == "user"
            ),
            None,
        )
        if user_message is None or not isinstance(user_message.get("content"), str):
            raise ChildRuntimeCorruptionError(
                "Child provider input has no text user message"
            )
        user_message["content"] = [
            {"type": "text", "text": user_message["content"]},
            *(
                {"type": "asset_ref", "asset_id": asset_id}
                for asset_id in media.asset_ids
            ),
        ]
        return media.extend_input(normalized), media.required_capabilities

    def _prepare_input_envelope(self, request: ChildSpawnRequest) -> ChildInputEnvelope:
        """Count once on the Main owner, before any Child acquisition locks."""

        self._assert_binding()
        kernel = self._production_kernel
        composition = kernel.composition
        materialization = composition.resolve_execution_materialization(
            request.task_execution_id,
        )
        settings = materialization.admission.task_settings_snapshot
        registry = composition.route_registry
        _ = registry.registry_sha256
        model_ref = request.allocation.proposed_model_option_ref
        route = self._routes.resolve(model_ref)
        template = registry._model_routes.get(model_ref)
        if (
            template is None
            or model_ref not in settings.allowed_child_model_refs
            or template.private_route_fingerprint != route.private_route_fingerprint
        ):
            raise ChildRuntimeBindingError("Child input lacks its admitted sealed model route")
        requested_tool_refs = tuple(sorted(request.capability_subset))
        allowed_tool_refs = frozenset(
            materialization.route.capability.allowed_tool_refs
        )
        registered_tools = {
            descriptor.descriptor_ref: descriptor
            for descriptor in composition.tool_registry.management_snapshot.descriptors
        }
        if not set(requested_tool_refs).issubset(allowed_tool_refs) or any(
            ref not in registered_tools for ref in requested_tool_refs
        ):
            raise ChildRuntimeBindingError(
                "Child input names an unavailable Task tool"
            )
        tools = tuple(
            ChildModelToolDescriptor(
                descriptor_ref=ref,
                name=registered_tools[ref].display_name,
                description=registered_tools[ref].description,
                input_schema=json.loads(
                    canonical_json_bytes(registered_tools[ref].input_schema)
                ),
            )
            for ref in requested_tool_refs
        )
        context_limit = calculate_effective_context_target(
            configured_target_tokens=settings.compression_target_tokens,
        )
        serialized = canonical_json_bytes(self._checked_model_input(
            delegated_objective=request.allocation.objective,
            completion_contract=request.allocation.completion_contract,
            input_artifacts=request.input_artifacts,
            tools=tools,
            effective_input_limit_tokens=context_limit.effective_input_limit_tokens,
        ))
        if estimate_provider_neutral_context_tokens_from_size(len(serialized)) > (
            context_limit.effective_input_limit_tokens
        ):
            raise ChildRuntimeCorruptionError(
                "Child width check produced an over-width input"
            )
        envelope = ChildInputEnvelope(
            request_sha256=request.request_sha256,
            generation=1,
            admission_task_settings_sha256=settings.snapshot_sha256,
            settings_revision=settings.settings_revision,
            model_option_ref=model_ref,
            provider_ref=template.provider_ref,
            private_route_fingerprint=route.private_route_fingerprint,
            physical_route_sha256=route.physical_route_sha256,
            context_limit=context_limit,
            tools=tools,
        )
        return envelope

    def _frozen_child_tranche(
        self, launch: ChildRuntimeLaunchRequest, *, parent_generation: int | None = None,
    ) -> BudgetVector:
        governor = self._production_kernel.composition.budget_governor
        if (
            type(governor) is not BudgetGovernor
            or governor._reader is not self._lifecycle
        ):
            raise ChildRuntimeBindingError("Child tranche lost its B06 owner")
        context = launch.context
        matches = tuple(
            item.reservation
            for item in governor.read_state(context.task_execution_id).reservations
            if item.reservation.reservation_id == context.budget_reservation_id
        )
        if len(matches) != 1:
            raise ChildRuntimeBindingError("Child tranche is not uniquely reserved")
        reservation = matches[0]
        if (
            reservation.kind is not ReservationKind.CHILD_TRANCHE
            or reservation.execution_id != context.task_execution_id
            or reservation.assignment_id != context.assignment_id
            or (
                parent_generation is not None
                and reservation.generation != parent_generation
            )
            or reservation.consumer.identity != context.child_identity
            or reservation.consumer.parent_main_agent != context.parent_main_agent
            or reservation.reserved_by.identity.as_ref() != context.parent_main_agent
        ):
            raise ChildRuntimeBindingError("Child tranche conflicts with its launch")
        return reservation.reserved

    def _physical_output_authorization_is_valid(
        self, launch: ChildRuntimeLaunchRequest, *, claimed_fact_sha256: str,
        parent_generation: int,
    ) -> bool:
        identity = self._identity(
            task_execution_id=launch.context.task_execution_id,
            assignment_id=launch.context.assignment_id,
            expected_generation=launch.generation,
        )
        state = self._store._read_fenced(identity)
        if state.claimed is None or canonical_sha256(state.claimed) != claimed_fact_sha256:
            raise ChildRuntimeConflictError("Child output gate lost its exact claim")
        envelope = launch.context.input_envelope
        if envelope is None:
            return False
        _ = self._frozen_child_tranche(
            launch, parent_generation=parent_generation,
        )
        route = self._routes.resolve(launch.context.model_option_ref)
        request = self._job_request(
            identity=identity, launch=launch, route=route,
        )
        return bool(
            envelope.generation == launch.generation
            and envelope.private_route_fingerprint == route.private_route_fingerprint
            and envelope.physical_route_sha256 == route.physical_route_sha256
            and estimate_provider_neutral_context_tokens_from_size(
                len(canonical_json_bytes(request.input))
            )
            <= envelope.context_limit.effective_input_limit_tokens
            and "max_tokens" not in request.parameters
            and canonical_sha256(request) == state.claimed.job_request_sha256
        )

    def _runtime_measurement(
        self,
        *,
        state: _ChildRuntimeState,
        measured_at_unix_ms: int,
        artifacts: tuple[ArtifactRef, ...] = (),
    ) -> MeasuredBudgetVector:
        claim = state.claimed
        if claim is None:
            raise ChildRuntimeCorruptionError("Child measurement lacks its claim")
        elapsed_from = (
            state.physical_start.started_at_unix_ms
            if state.physical_start is not None else claim.claimed_at_unix_ms
        )
        elapsed_until = measured_at_unix_ms
        if state.terminal is not None:
            elapsed_until = state.terminal.report.reported_at_unix_ms
        elif state.cancellations:
            elapsed_until = state.cancellations[-1].receipt.cancelled_at_unix_ms
        elapsed = max(0, elapsed_until - elapsed_from)
        request = self._job_request(
            identity=claim.identity, launch=claim.launch_request,
            route=claim.route_registration,
        )
        unique_artifacts = {artifact.artifact_ref: artifact for artifact in artifacts}
        for artifact in unique_artifacts.values():
            self.task_store.read_artifact(claim.identity.execution_id, artifact)
        artifact_bytes = sum(artifact.size_bytes for artifact in unique_artifacts.values())
        # Only already-durable runtime products belong here. B08 measures its
        # later result/outbox/inbox products after their own commit.
        logical_bytes = sum(
            len(canonical_json_bytes(_child_meter_free_payload(fact)))
            for fact in (
                state.claimed, state.physical_start, state.launch_aborted,
                state.lease, *state.turns, state.terminal, *state.cancellations,
            )
            if fact is not None
        )
        # The owned Child path is one CHAT without a tool coordinator. Its
        # elapsed time is controller occupancy, not provider CPU time; it does
        # not create separate model/UI projection artifacts.
        known = {
            "wall_time_ms": elapsed,
            "active_time_ms": elapsed,
            "main_lease_ms": 0,
            # The B08 runtime/slot lease remains held until absent-runtime
            # cleanup, even when its provider terminal is already durable.
            "child_lease_ms": (
                max(0, measured_at_unix_ms - state.lease.lease.launched_at_unix_ms)
                if state.lease is not None else 0
            ),
            "tool_cost_units": 0,
            "search_queries": 0,
            "page_reads": 0,
            "site_rate_units": 0,
            "model_retries": 0,
            "tool_retries": 0,
            "protocol_corrections": 0,
            "artifact_bytes": artifact_bytes,
            "model_projection_bytes": 0,
            "ui_projection_bytes": 0,
            "step_working_set_bytes": len(canonical_json_bytes(request.input)) + artifact_bytes,
            "database_write_bytes": logical_bytes,
        }
        return MeasuredBudgetVector.from_framework_usage(**known)

    def ensure_launched(
        self,
        request: ChildRuntimeLaunchRequest,
        *,
        physical_start_authority: object,
    ) -> ChildRuntimeLease:
        from .kernel import (
            CanonicalChildAllocationProof,
            _KernelChildPhysicalStartRejected,
            _kernel_child_provider_adapter_is_exact,
        )

        if (
            type(request) is not ChildRuntimeLaunchRequest
            or not _kernel_child_provider_adapter_is_exact(
                physical_start_authority,
                self,
            )
        ):
            raise ChildRuntimeConflictError(
                "Child runtime requires its exact kernel physical-start verifier"
            )
        self._assert_binding()
        context = request.context
        identity = self._identity(
            task_execution_id=context.task_execution_id,
            assignment_id=context.assignment_id,
            expected_generation=request.generation,
        )
        route = self._routes.resolve(context.model_option_ref)
        job_request = self._job_request(
            identity=identity,
            launch=request,
            route=route,
        )
        with self._store.execution_guard(identity):
            state = self._store._read_fenced(identity)
            if state.claimed is not None:
                if (
                    state.claimed.launch_request != request
                    or state.claimed.route_registration != route
                    or state.claimed.job_request_sha256
                    != canonical_sha256(job_request.model_dump(mode="json"))
                ):
                    raise ChildRuntimeConflictError(
                        "Child runtime generation was claimed by another assignment"
                    )
            else:
                now = self._time.read_current_time_unix_ms(
                    identity.execution_id
                )
                claim_values = {
                    "identity": identity,
                    "launch_request": request,
                    "launch_request_sha256": canonical_sha256(request),
                    "route_registration": route,
                    "job_id": job_request.job_id,
                    "job_step_id": job_request.step_id,
                    "job_request_sha256": canonical_sha256(
                        job_request.model_dump(mode="json")
                    ),
                    "claimed_at_unix_ms": max(now, request.requested_at_unix_ms),
                    "measurement_method_ref": CHILD_RUNTIME_MEASUREMENT_METHOD,
                }
                claim = _create_fact(_ChildRuntimeClaimedFact, claim_values)
                state = self._store.append_fenced(
                    identity,
                    event_type=_CLAIMED_EVENT,
                    fact=claim,
                    occurred_at_unix_ms=claim.claimed_at_unix_ms,
                    idempotency_suffix="claimed",
                )
            if state.lease is not None:
                return state.lease.lease
            assert state.claimed is not None
            if state.launch_aborted is not None:
                physical_start_authority._record_launch_abort(
                    self,
                    state.launch_aborted.receipt,
                )
                raise ChildRuntimeLaunchNotExecutedError(
                    state.launch_aborted.receipt
                )
            send_now = state.physical_start is None
            if send_now:
                claimed_sha256 = canonical_sha256(state.claimed)
                try:
                    with physical_start_authority._physical_start_scope(
                        self,
                        request,
                        claimed_fact_sha256=claimed_sha256,
                    ) as (allocation_proof, trusted_now):
                        if type(allocation_proof) is not CanonicalChildAllocationProof:
                            raise ChildRuntimeConflictError(
                                "kernel Child allocation proof type is foreign"
                            )
                        physical_values = {
                            "identity": identity,
                            "claimed_fact_sha256": claimed_sha256,
                            "allocation_proof": allocation_proof.model_dump(mode="json"),
                            "allocation_proof_sha256": canonical_sha256(
                                allocation_proof
                            ),
                            "physical_start_ref": (
                                f"child-physical-start-{identity.identity_sha256[:48]}"
                            ),
                            "started_at_unix_ms": max(
                                trusted_now,
                                state.claimed.claimed_at_unix_ms,
                            ),
                        }
                        physical = _create_fact(
                            _ChildRuntimePhysicalStartFact,
                            physical_values,
                        )
                        state = self._store.append_fenced(
                            identity,
                            event_type=_PHYSICAL_STARTED_EVENT,
                            fact=physical,
                            occurred_at_unix_ms=physical.started_at_unix_ms,
                            idempotency_suffix="physical-started",
                        )
                except _KernelChildPhysicalStartRejected as rejection:
                    receipt = physical_start_authority._launch_abort_receipt(
                        self,
                        request,
                        claimed_fact_sha256=claimed_sha256,
                        rejection=rejection,
                    )
                    aborted = _create_fact(
                        _ChildRuntimeLaunchAbortedFact,
                        {
                            "identity": identity,
                            "claimed_fact_sha256": claimed_sha256,
                            "receipt": receipt,
                        },
                    )
                    state = self._store.append_fenced(
                        identity,
                        event_type=_LAUNCH_ABORTED_EVENT,
                        fact=aborted,
                        occurred_at_unix_ms=receipt.aborted_at_unix_ms,
                        idempotency_suffix="launch-aborted",
                    )
                    assert state.launch_aborted is not None
                    physical_start_authority._record_launch_abort(
                        self,
                        state.launch_aborted.receipt,
                    )
                    raise ChildRuntimeLaunchNotExecutedError(
                        state.launch_aborted.receipt
                    ) from rejection
            else:
                allocation_proof = (
                    physical_start_authority._historical_physical_start_proof(
                        self,
                        request,
                        state.physical_start,
                    )
                )
            assert state.physical_start is not None
            if (
                type(allocation_proof) is not CanonicalChildAllocationProof
                or state.physical_start.allocation_proof
                != allocation_proof.model_dump(mode="json")
                or state.physical_start.allocation_proof_sha256
                != canonical_sha256(allocation_proof)
            ):
                raise ChildRuntimeConflictError(
                    "Child physical start allocation proof changed"
                )
            if send_now:
                try:
                    self._runtime_call(
                        "submit",
                        job_request,
                        submit_identity=identity,
                    )
                except Exception:
                    # A thrown response cannot distinguish rejection from an
                    # accepted physical send. Poll the deterministic handle;
                    # never issue a second physical submission.
                    try:
                        self._runtime_call(
                            "poll", job_request.job_id, job_request.step_id
                        )
                    except Exception:
                        pass
            lease = ChildRuntimeLease(
                task_execution_id=identity.execution_id,
                assignment_id=identity.assignment_id,
                child_identity=request.context.child_identity,
                session_id=self._session_id(identity),
                generation=identity.generation,
                launch_receipt_ref=self._launch_receipt_ref(identity),
                launch_request_sha256=canonical_sha256(request),
                launch_idempotency_key=request.launch_idempotency_key,
                requested_at_unix_ms=request.requested_at_unix_ms,
                launched_at_unix_ms=max(
                    request.requested_at_unix_ms,
                    state.physical_start.started_at_unix_ms,
                ),
            )
            lease_values = {
                "identity": identity,
                "claimed_fact_sha256": canonical_sha256(state.claimed),
                "physical_start_fact_sha256": canonical_sha256(
                    state.physical_start
                ),
                "lease": lease,
            }
            lease_fact = _create_fact(_ChildRuntimeLeaseFact, lease_values)
            state = self._store.append_fenced(
                identity,
                event_type=_LEASED_EVENT,
                fact=lease_fact,
                occurred_at_unix_ms=lease.launched_at_unix_ms,
                idempotency_suffix="leased",
            )
            assert state.lease is not None
            return state.lease.lease

    def verify_launch(
        self,
        request: ChildRuntimeLaunchRequest,
        lease: ChildRuntimeLease,
    ) -> bool:
        try:
            self._assert_binding()
            identity = self._identity(
                task_execution_id=request.context.task_execution_id,
                assignment_id=request.context.assignment_id,
                expected_generation=request.generation,
            )
            state = self._store.read(identity)
            return bool(
                state.claimed is not None
                and state.claimed.launch_request == request
                and state.lease is not None
                and state.lease.lease == lease
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False


class _ConsumeAuthorizationFact(WorkbenchV2Contract):
    authorization: ChildResultConsumeAuthorization
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("Child consume authorization fact digest does not match")
        return self


class _ConsumeAuthorizationStore:
    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.data_root = task_store.data_root
        self._root = self.data_root / "v2_child_consume_authorizations"
        self._items = self._root / "items"
        self._locks = self._root / ".locks"
        task_locks = self.data_root / "task_state_v2" / ".locks"
        with _PinnedDirectoryAuthority(
            (self._root, self._items, self._locks, task_locks),
            create=True,
        ):
            pass
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_locks,
            authority_paths=(self._root, self._items, self._locks),
        )
        self._startup_gate.initialize_empty_root()

    def _authority(self) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (self.data_root, self._root, self._items, self._locks),
            create=True,
        )

    @staticmethod
    def _key(receipt_ref: str) -> str:
        return hashlib.sha256(receipt_ref.encode("utf-8")).hexdigest()

    def _ledger(self, receipt_ref: str) -> ImmutableJsonLedger:
        key = self._key(receipt_ref)
        return ImmutableJsonLedger(
            self._items / key,
            ledger_id=f"b08-child-consume:{key}",
            ledger_kind=_CONSUME_LEDGER_KIND,
            writer_lock_path=self._locks / f"{key}.lock",
            trusted_runtime_root=self.data_root,
        )

    def read(self, receipt_ref: str) -> _ConsumeAuthorizationFact | None:
        with self._startup_gate.fresh_runtime_fence(), self._authority():
            try:
                transactions = self._ledger(receipt_ref).read_transactions()
            except StoreError as exc:
                raise ChildRuntimeCorruptionError(
                    "Child consume authorization ledger cannot be recovered"
                ) from exc
            if not transactions:
                return None
            if len(transactions) != 1:
                raise ChildRuntimeCorruptionError(
                    "Child consume authorization has multiple facts"
                )
            transaction = transactions[0]
            if (
                transaction.ledger_kind != _CONSUME_LEDGER_KIND
                or len(transaction.events) != 1
                or transaction.events[0].event_type != _CONSUME_AUTHORIZED_EVENT
            ):
                raise ChildRuntimeCorruptionError(
                    "Child consume authorization ledger shape is invalid"
                )
            try:
                return projection_event_value(_ConsumeAuthorizationFact, transaction.events[0])
            except (TypeError, ValueError) as exc:
                raise ChildRuntimeCorruptionError(
                    "Child consume authorization fact is invalid"
                ) from exc

    def put(self, fact: _ConsumeAuthorizationFact) -> _ConsumeAuthorizationFact:
        authorization = fact.authorization
        existing = self.read(authorization.authorization_receipt_ref)
        if existing is not None:
            if existing != fact:
                raise ChildRuntimeConflictError(
                    "Child consume authorization receipt was reused"
                )
            return existing
        key = self._key(authorization.authorization_receipt_ref)
        with self._startup_gate.fresh_runtime_fence(), self._authority():
            ledger = self._ledger(authorization.authorization_receipt_ref)
            head = ledger.load_head()
            event = LedgerEvent.create(
                event_id=f"b08-child-consume-{key[:40]}",
                event_type=_CONSUME_AUTHORIZED_EVENT,
                task_execution_id=authorization.task_execution_id,
                payload=fact.model_dump(mode="json"),
                artifact_refs=(),
                occurred_at_unix_ms=authorization.issued_at_unix_ms,
            )
            remember_domain_payload(event, lineage=type(fact), envelope=None, body=fact)
            try:
                ledger.commit(
                    (event,),
                    expected_sequence=head.sequence,
                    expected_generation=head.generation,
                    new_generation=1 if head.generation == 0 else None,
                    idempotency_key=f"b08-child-consume-{key[:40]}",
                    committed_at_unix_ms=authorization.issued_at_unix_ms,
                )
            except IdempotencyConflictError as exc:
                raise ChildRuntimeConflictError(
                    "Child consume authorization idempotency changed"
                ) from exc
            except LedgerConflictError as exc:
                recovered = self.read(authorization.authorization_receipt_ref)
                if recovered == fact:
                    return recovered
                raise ChildRuntimeConflictError(
                    "Child consume authorization writer lost its fence"
                ) from exc
            except (LedgerCorruptionError, StoreError) as exc:
                recovered = self.read(authorization.authorization_receipt_ref)
                if recovered == fact:
                    return recovered
                raise ChildRuntimeCorruptionError(
                    "Child consume authorization could not be committed"
                ) from exc
        durable = self.read(authorization.authorization_receipt_ref)
        if durable != fact:
            raise ChildRuntimeCorruptionError(
                "Child consume authorization did not become durable"
            )
        return durable


class MainChildAuthorizationPort:
    """Verifies spawn MACs and durably issues current-Main result consumes."""

    def __init__(
        self,
        *,
        lifecycle: LifecycleController,
        task_store: TaskExecutionStore,
        current_time_authority: ChildCurrentTimeAuthorityPort,
        composition_capability: object,
    ) -> None:
        try:
            lifecycle._validate_child_controller_composition_capability(
                composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise ChildRuntimeBindingError(
                "Child authorization port lacks its composition capability"
            ) from exc
        if (
            type(lifecycle) is not LifecycleController
            or type(task_store) is not TaskExecutionStore
            or lifecycle.task_store is not task_store
            or not getattr(composition_capability, "_production", False)
        ):
            raise ChildRuntimeBindingError(
                "Child authorization port is outside the canonical root"
            )
        self.lifecycle = lifecycle
        self.task_store = task_store
        self.data_root = task_store.data_root
        self._time = current_time_authority
        self._capability = composition_capability
        self._consume_store = _ConsumeAuthorizationStore(task_store)

    def verify_spawn_authorization(
        self,
        *,
        request,
        authorization,
        view,
        trusted_now_unix_ms,
    ) -> bool:
        return self.lifecycle._verify_child_spawn_authorization(
            composition_capability=self._capability,
            authorization=authorization,
            request=request,
            view=view,
            trusted_now_unix_ms=trusted_now_unix_ms,
        )

    def issue_consume(
        self,
        *,
        view: LifecycleView,
        assignment_id: str,
        review: ParentReviewDisposition,
        lease_fence: object,
    ) -> ChildResultConsumeAuthorization:
        canonical_view = self.lifecycle.read_lifecycle_view(view.execution_id)
        session = canonical_view.current_session
        assignment = next(
            (
                item
                for item in canonical_view.child_assignments
                if item.assignment_id == assignment_id
            ),
            None,
        )
        now = self._time.read_current_time_unix_ms(
            canonical_view.execution_id
        )
        if (
            canonical_view != view
            or assignment is None
            or assignment.child_result_record_id is None
            or session is None
            or session.lease_id is None
            or session.lease_owner_ref is None
            or session.lease_deadline_unix_ms is None
            or getattr(lease_fence, "task_execution_id", None)
            != canonical_view.execution_id
            or getattr(lease_fence, "session_id", None) != session.session_id
            or getattr(lease_fence, "lease_id", None) != session.lease_id
            or getattr(lease_fence, "lease_owner_ref", None)
            != session.lease_owner_ref
            or getattr(lease_fence, "generation", None)
            != canonical_view.generation
            or getattr(lease_fence, "lease_deadline_unix_ms", None)
            != session.lease_deadline_unix_ms
            or now >= session.lease_deadline_unix_ms
        ):
            raise ChildAuthorizationError(
                "Child result consume lacks the current trusted Main lease"
            )
        receipt_ref = (
            f"child-consume-{canonical_sha256([canonical_view.execution_id, assignment_id, review.value, canonical_view.head_sequence])[:48]}"
        )
        values = {
            "task_execution_id": canonical_view.execution_id,
            "assignment_id": assignment_id,
            "review": review.value,
            "main_owner": AgentExecutionOwner(
                task_execution_id=canonical_view.execution_id,
                identity=canonical_view.main_agent.identity,
            ),
            "main_session_id": session.session_id,
            "main_lease_id": session.lease_id,
            "lease_owner_ref": session.lease_owner_ref,
            "generation": canonical_view.generation,
            "predecessor_sequence": canonical_view.head_sequence,
            "predecessor_sha256": canonical_view.head_transaction_sha256,
            "lease_deadline_unix_ms": session.lease_deadline_unix_ms,
            "issued_at_unix_ms": now,
            "authorization_receipt_ref": receipt_ref,
        }
        authorization = ChildResultConsumeAuthorization(
            **values,
            authorization_sha256=canonical_sha256(
                {
                    "schema_version": "1.0",
                    **{
                        key: (
                            value.model_dump(mode="json")
                            if isinstance(value, WorkbenchV2Contract)
                            else value
                        )
                        for key, value in values.items()
                    },
                }
            ),
        )
        fact_values = {"authorization": authorization}
        fact = _ConsumeAuthorizationFact(
            **fact_values,
            fact_sha256=canonical_sha256(
                {"authorization": authorization.model_dump(mode="json")}
            ),
        )
        return self._consume_store.put(fact).authorization

    def verify_consume_authorization(
        self,
        *,
        authorization: ChildResultConsumeAuthorization,
        view: LifecycleView,
        assignment: ChildAssignment,
        trusted_now_unix_ms: int,
    ) -> bool:
        try:
            durable = self._consume_store.read(
                authorization.authorization_receipt_ref
            )
            session = view.current_session
            return bool(
                durable is not None
                and durable.authorization == authorization
                and self.lifecycle.read_lifecycle_view(view.execution_id) == view
                and session is not None
                and authorization.task_execution_id == view.execution_id
                and authorization.assignment_id == assignment.assignment_id
                and assignment.child_result_record_id is not None
                and authorization.main_owner.identity == view.main_agent.identity
                and authorization.main_session_id == session.session_id
                and authorization.main_lease_id == session.lease_id
                and authorization.lease_owner_ref == session.lease_owner_ref
                and authorization.generation == view.generation
                and authorization.predecessor_sequence == view.head_sequence
                and authorization.predecessor_sha256
                == view.head_transaction_sha256
                and authorization.issued_at_unix_ms <= trusted_now_unix_ms
                and trusted_now_unix_ms < authorization.lease_deadline_unix_ms
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False


class ChildRuntimeBinding:
    """Opaque B08 bundle issued only by the unique production kernel."""

    __slots__ = (
        "_active",
        "_artifact_authority",
        "_authorization_port",
        "_budget_port",
        "_controller",
        "_domain_verifier",
        "_identity_allocator",
        "_issuer",
        "_kernel_issuer",
        "_lifecycle",
        "_main_spawn_issuer",
        "_name_catalog",
        "_notifier",
        "_route_registry",
        "_runtime_port",
        "_task_store",
        "_time_authority",
        "_sealed",
    )

    def __init__(
        self,
        *,
        active: bool,
        issuer: object,
        task_store: TaskExecutionStore | None = None,
        lifecycle: LifecycleController | None = None,
        identity_allocator: IdentityAllocator | None = None,
        name_catalog: NameCatalog | None = None,
        route_registry: ManagedChildRuntimeRouteRegistry | None = None,
        runtime_port: object | None = None,
        budget_port: B06ChildTranchePort | None = None,
        authorization_port: MainChildAuthorizationPort | None = None,
        artifact_authority: CanonicalChildArtifactAuthority | None = None,
        notifier: DurableCompletionNotifier | None = None,
        time_authority: ChildCurrentTimeAuthorityPort | None = None,
        domain_verifier: B08DomainVerifier | None = None,
        controller: ChildDelegationController | None = None,
        main_spawn_issuer: object | None = None,
        kernel_issuer: object | None = None,
    ) -> None:
        if issuer is not _BINDING_ISSUER:
            raise ChildRuntimeBindingError("Child runtime binding issuer is invalid")
        object.__setattr__(self, "_sealed", False)
        object.__setattr__(self, "_active", active)
        object.__setattr__(self, "_issuer", issuer)
        object.__setattr__(self, "_kernel_issuer", kernel_issuer)
        object.__setattr__(self, "_task_store", task_store)
        object.__setattr__(self, "_lifecycle", lifecycle)
        object.__setattr__(self, "_identity_allocator", identity_allocator)
        object.__setattr__(self, "_name_catalog", name_catalog)
        object.__setattr__(self, "_route_registry", route_registry)
        object.__setattr__(self, "_runtime_port", runtime_port)
        object.__setattr__(self, "_budget_port", budget_port)
        object.__setattr__(self, "_authorization_port", authorization_port)
        object.__setattr__(self, "_artifact_authority", artifact_authority)
        object.__setattr__(self, "_notifier", notifier)
        object.__setattr__(self, "_time_authority", time_authority)
        object.__setattr__(self, "_domain_verifier", domain_verifier)
        object.__setattr__(self, "_controller", controller)
        object.__setattr__(self, "_main_spawn_issuer", main_spawn_issuer)
        object.__setattr__(self, "_sealed", True)
        if active and not self.production_composed:
            raise ChildRuntimeBindingError(
                "Child runtime production binding self-check failed"
            )

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ChildRuntimeBindingError("Child runtime binding is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("Child runtime binding cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child runtime binding cannot be copied")

    def __reduce__(self):
        raise TypeError("Child runtime binding cannot be serialized")

    @property
    def production_composed(self) -> bool:
        return self._production_binding_is_exact(require_runtime_running=True)

    def _production_binding_is_exact(
        self,
        *,
        require_runtime_running: bool,
    ) -> bool:
        if (
            not getattr(self, "_sealed", False)
            or not getattr(self, "_active", False)
            or getattr(self, "_issuer", None) is not _BINDING_ISSUER
            or type(require_runtime_running) is not bool
        ):
            return False
        try:
            from .kernel import (
                KernelChildProviderExecutionAdapter,
                KernelMainChildExecutionAuthority,
                _kernel_child_runtime_issuer_is_exact,
            )

            lifecycle = self._lifecycle
            controller = self._controller
            verifier = self._domain_verifier
            runtime_port = self._runtime_port
            budget_port = self._budget_port
            authorization = self._authorization_port
            notifier = self._notifier
            artifact_authority = self._artifact_authority
            return bool(
                type(self._task_store) is TaskExecutionStore
                and type(lifecycle) is LifecycleController
                and lifecycle.task_store is self._task_store
                and type(self._identity_allocator) is IdentityAllocator
                and self._identity_allocator.data_root == self._task_store.data_root
                and type(self._name_catalog) is NameCatalog
                and type(self._route_registry)
                is ManagedChildRuntimeRouteRegistry
                and type(runtime_port) is KernelChildProviderExecutionAdapter
                and runtime_port._kernel.task_store is self._task_store
                and (
                    not require_runtime_running
                    or runtime_port._raw_port._runtime.health().get("running")
                    is True
                )
                and _kernel_child_runtime_issuer_is_exact(
                    self._kernel_issuer,
                    kernel=runtime_port._kernel,
                )
                and type(self._time_authority)
                is KernelMainChildExecutionAuthority
                and self._time_authority
                is runtime_port._kernel._child_main_authority
                and type(budget_port) is B06ChildTranchePort
                and budget_port.lifecycle is lifecycle
                and type(authorization) is MainChildAuthorizationPort
                and authorization.lifecycle is lifecycle
                and type(notifier) is DurableCompletionNotifier
                and notifier.task_store is self._task_store
                and type(artifact_authority)
                is CanonicalChildArtifactAuthority
                and artifact_authority.task_store is self._task_store
                and type(verifier) is B08DomainVerifier
                and verifier.production_composed
                and type(controller) is ChildDelegationController
                and controller.production_composed
                and controller.task_store is self._task_store
                and controller.lifecycle is lifecycle
                and controller.identity_allocator is self._identity_allocator
                and controller.name_catalog is self._name_catalog
                and controller.runtime_port is runtime_port
                and controller.budget_port is budget_port
                and controller.authorization_port is authorization
                and controller.artifact_authority is artifact_authority
                and controller.notifier is notifier
                and lifecycle._domain_mutation_verifiers.get(
                    CHILD_CONTROLLER_AUTHORITY_REF
                )
                is verifier
            )
        except (AttributeError, RuntimeError, TypeError, ValueError):
            return False

    def _require_active(self) -> None:
        if not self.production_composed:
            raise ChildRuntimeDormantError(
                "B08 production binding is dormant or no longer exact"
            )

    def startup_recovery_controllers(
        self,
        execution_ids: tuple[str, ...],
    ) -> dict[str, object]:
        self._require_active()
        if len(set(execution_ids)) != len(execution_ids) or any(
            not isinstance(item, str) or not item for item in execution_ids
        ):
            raise ChildRuntimeBindingError(
                "B08 startup recovery execution ids are invalid"
            )
        assert self._controller is not None
        return {execution_id: self._controller for execution_id in execution_ids}


def _compose_child_runtime_binding_for_kernel(
    *,
    kernel: object,
    runtime: WorkbenchRuntime,
    provider_routes: tuple[object, ...],
) -> ChildRuntimeBinding:
    """Atomically compose B08 under the unique kernel's private issuer."""

    from .kernel import (
        KernelMainChildExecutionAuthority,
        _claim_child_runtime_kernel_issuer,
        _issue_kernel_child_provider_execution_adapter,
    )
    from .provider_runtime import ProviderRuntimeRouteRegistration

    composition = getattr(kernel, "composition", None)
    task_store = getattr(kernel, "task_store", None)
    lifecycle = getattr(composition, "lifecycle", None)
    budget_governor = getattr(composition, "budget_governor", None)
    admission = getattr(composition, "admission", None)
    identity_allocator = getattr(admission, "identity_allocator", None)
    name_catalog = getattr(admission, "name_catalog", None)
    time_authority = getattr(kernel, "_child_main_authority", None)
    if (
        type(task_store) is not TaskExecutionStore
        or type(lifecycle) is not LifecycleController
        or type(identity_allocator) is not IdentityAllocator
        or type(name_catalog) is not NameCatalog
        or type(budget_governor) is not BudgetGovernor
        or type(runtime) is not WorkbenchRuntime
        or not provider_routes
        or any(
            type(item) is not ProviderRuntimeRouteRegistration
            for item in provider_routes
        )
        or type(time_authority) is not KernelMainChildExecutionAuthority
        or lifecycle.task_store is not task_store
        or identity_allocator.data_root != task_store.data_root
        or budget_governor._reader is not lifecycle
        or budget_governor._authority_ref != B06_AUTHORITY_REF
        or getattr(runtime, "_execution_coordinator", object()) is not None
        or getattr(runtime, "_v2_child_runtime_owner", None) is not None
        or runtime.health().get("running") is not True
    ):
        raise ChildRuntimeBindingError(
            "B08 dependencies do not share the unique production root"
        )
    registrations: dict[str, ChildRuntimeRouteRegistration] = {}
    for provider_registration in provider_routes:
        route = provider_registration.route
        registration = registrations.get(route.model_option_ref)
        candidate = ChildRuntimeRouteRegistration.from_provider_registration(
            runtime=runtime,
            provider_registration=provider_registration,
        )
        if registration is not None and registration != candidate:
            raise ChildRuntimeBindingError(
                "B08 logical model maps to multiple private routes"
            )
        registrations[route.model_option_ref] = candidate
    route_registry = ManagedChildRuntimeRouteRegistry(
        runtime=runtime,
        registrations=tuple(registrations[key] for key in sorted(registrations)),
        provider_registrations=provider_routes,
    )
    budget_governor._require_composed()
    issuer = _claim_child_runtime_kernel_issuer(
        kernel,
        task_store=task_store,
        lifecycle=lifecycle,
        budget_governor=budget_governor,
    )
    staging = kernel._child_runtime_staging
    staging["issuer"] = issuer

    composition_bundle = lifecycle._issue_child_delegation_composition(
        _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
        _production=True,
        current_time_authority=time_authority,
    )
    capability = composition_bundle.controller_capability
    staging["capability"] = capability
    staging["main_spawn_issuer"] = composition_bundle.main_spawn_issuer
    artifact_authority = CanonicalChildArtifactAuthority(task_store)
    raw_runtime_port = WorkbenchChildRuntimePort(
        task_store=task_store,
        runtime=runtime,
        route_registry=route_registry,
        current_time_authority=time_authority,
        artifact_authority=artifact_authority,
        _production_lifecycle=lifecycle,
        _production_composition_capability=capability,
        _production_kernel=kernel,
    )
    staging["raw_runtime_port"] = raw_runtime_port
    runtime_port = _issue_kernel_child_provider_execution_adapter(
        issuer,
        raw_port=raw_runtime_port,
    )
    staging["runtime_port"] = runtime_port
    authorization_port = MainChildAuthorizationPort(
        lifecycle=lifecycle,
        task_store=task_store,
        current_time_authority=time_authority,
        composition_capability=capability,
    )
    notifier = DurableCompletionNotifier(
        task_store=task_store,
        current_time_authority=time_authority,
        _production_lifecycle=lifecycle,
        _production_composition_capability=capability,
    )
    closure_verifier = B08ChildClosureVerifier(task_store)
    unpublished_verifier = B08UnpublishedChildTrancheVerifier(task_store)
    dispatch_verifier = B08DispatchBindingVerifier(task_store)
    usage_verifier = B08ChildUsageMeasurementVerifier(task_store)
    budget_port = B06ChildTranchePort(
        governor=budget_governor,
        lifecycle=lifecycle,
        closure_verifier=closure_verifier,
    )

    def policy_for(view: LifecycleView):
        materialization = composition.resolve_execution_materialization(
            view.execution_id
        )
        physical_matches = tuple(
            registration
            for registration in provider_routes
            if registration.accepts_task_route(materialization.route)
        )
        if len(physical_matches) != 1:
            raise ChildRuntimeBindingError(
                "Child Task route lacks one physical provider registration"
            )
        managed = kernel.managed_child_policy(execution_id=view.execution_id)
        if (
            managed.admission_task_settings_sha256
            != materialization.admission_task_settings_sha256
        ):
            raise ChildRuntimeBindingError(
                "Child policy and Task route do not share admission authority"
            )
        registered = set(route_registry.registered_model_refs)
        if any(item not in registered for item in managed.allowed_model_refs):
            raise ChildRuntimeBindingError(
                "frozen Child model allowlist is not management-registered"
            )
        return managed

    def allowed_model_refs(view: LifecycleView) -> tuple[str, ...]:
        return policy_for(view).allowed_model_refs

    def route_resolver(model_option_ref: str) -> ChildModelRoute:
        registration = route_registry.resolve(model_option_ref)
        return ChildModelRoute(
            model_option_ref=model_option_ref,
            private_route_fingerprint=registration.private_route_fingerprint,
        )

    def parent_capabilities(view: LifecycleView) -> tuple[str, ...]:
        return policy_for(view).parent_capabilities

    def slot_limit(view: LifecycleView) -> int:
        return policy_for(view).child_slots_per_main

    domain_verifier = B08DomainVerifier(
        task_store,
        identity_allocator=identity_allocator,
        name_catalog=name_catalog,
        budget_port=budget_port,
        runtime_port=runtime_port,
        authorization_port=authorization_port,
        artifact_authority=artifact_authority,
        notifier=notifier,
        allowed_model_refs=allowed_model_refs,
        route_resolver=route_resolver,
        parent_capabilities=parent_capabilities,
        slot_limit=slot_limit,
        current_time_authority=time_authority,
        _production_lifecycle=lifecycle,
        _production_composition_capability=capability,
    )
    barrier_verifier = B08BarrierVerifier(
        task_store=task_store,
        identity_allocator=identity_allocator,
        budget_port=budget_port,
    )
    budget_governor._bind_b08_authorities(
        composition_capability=capability,
        child_closure_verifier=closure_verifier,
        unpublished_child_tranche_verifier=unpublished_verifier,
        dispatch_binding_verifier=dispatch_verifier,
        usage_measurement_verifier=usage_verifier,
    )
    staging.update(
        {
            "budget_bound": budget_governor,
            "closure_verifier": closure_verifier,
            "unpublished_verifier": unpublished_verifier,
            "dispatch_verifier": dispatch_verifier,
            "usage_verifier": usage_verifier,
        }
    )
    lifecycle._install_child_delegation_verifiers(
        composition_capability=capability,
        domain_verifier=domain_verifier,
        barrier_verifier=barrier_verifier,
    )
    staging["domain_verifier"] = domain_verifier
    staging["barrier_verifier"] = barrier_verifier
    controller = ChildDelegationController(
        lifecycle=lifecycle,
        task_store=task_store,
        identity_allocator=identity_allocator,
        name_catalog=name_catalog,
        budget_port=budget_port,
        runtime_port=runtime_port,
        authorization_port=authorization_port,
        artifact_authority=artifact_authority,
        notifier=notifier,
        allowed_model_refs=allowed_model_refs,
        route_resolver=route_resolver,
        parent_capabilities=parent_capabilities,
        _production_composition_capability=capability,
        slot_limit=slot_limit,
        current_time_authority=time_authority,
        final_store=kernel.final_store,
    )
    binding = ChildRuntimeBinding(
        active=True,
        issuer=_BINDING_ISSUER,
        task_store=task_store,
        lifecycle=lifecycle,
        identity_allocator=identity_allocator,
        name_catalog=name_catalog,
        route_registry=route_registry,
        runtime_port=runtime_port,
        budget_port=budget_port,
        authorization_port=authorization_port,
        artifact_authority=artifact_authority,
        notifier=notifier,
        time_authority=time_authority,
        domain_verifier=domain_verifier,
        controller=controller,
        main_spawn_issuer=composition_bundle.main_spawn_issuer,
        kernel_issuer=issuer,
    )
    kernel._attach_child_runtime_binding(binding, issuer=issuer)
    staging["binding"] = binding
    return binding


def _rollback_child_runtime_composition_for_kernel(kernel: object) -> None:
    """Compensate an unpublished B08 graph during kernel activation failure."""

    staging = getattr(kernel, "_child_runtime_staging", None)
    if type(staging) is not dict:
        raise ChildRuntimeBindingError("B08 rollback staging root is missing")
    binding = getattr(kernel, "_child_runtime_binding", None) or staging.get(
        "binding"
    )
    issuer = staging.get("issuer") or getattr(
        kernel,
        "_child_runtime_issuer",
        None,
    )
    adapter = staging.get("runtime_port") or getattr(
        binding,
        "_runtime_port",
        None,
    )
    raw_runtime_port = staging.get("raw_runtime_port") or getattr(
        adapter,
        "_raw_port",
        None,
    )
    capability = staging.get("capability") or getattr(
        getattr(binding, "_controller", None),
        "_production_composition_capability",
        None,
    )
    domain_verifier = staging.get("domain_verifier") or getattr(
        binding,
        "_domain_verifier",
        None,
    )
    barrier_verifier = staging.get("barrier_verifier")
    tool_intent_verifier = staging.get("tool_intent_verifier")
    # Release the physical broker claim first.  Every logical B08 authority
    # below is the evidence required to retry or diagnose this exact release.
    if raw_runtime_port is not None:
        raw_runtime_port._rollback_kernel_claim()
    elif getattr(kernel._child_runtime, "_v2_child_runtime_owner", None) is not None:
        raise ChildRuntimeBindingError(
            "B08 physical Child ownership lacks its exact rollback port"
        )
    if tool_intent_verifier is not None:
        try:
            tool_intent_verifier.rollback_child_intent_reader(raw_runtime_port)
        except Exception as error:
            errors = [error]
        else:
            errors = []
    else:
        errors = []
    if binding is not None and getattr(kernel, "_child_runtime_binding", None) is binding:
        try:
            main_authority = getattr(kernel, "_child_main_authority", None)
            raw_issuer = getattr(binding, "_main_spawn_issuer", None)
            if getattr(adapter, "_binding", None) is binding:
                adapter._rollback_activation(binding)
            if getattr(main_authority, "_raw_issuer", None) is raw_issuer:
                main_authority._rollback_raw_issuer(raw_issuer)
            object.__setattr__(kernel, "_child_runtime_binding", None)
        except Exception as error:
            errors.append(error)
    if staging.get("budget_bound") is not None:
        try:
            staging["budget_bound"]._rollback_b08_authorities(
                composition_capability=capability,
                child_closure_verifier=staging["closure_verifier"],
                unpublished_child_tranche_verifier=staging[
                    "unpublished_verifier"
                ],
                dispatch_binding_verifier=staging["dispatch_verifier"],
                usage_measurement_verifier=staging["usage_verifier"],
            )
        except Exception as error:
            errors.append(error)
    if capability is not None:
        try:
            kernel.composition.lifecycle._rollback_child_delegation_composition(
                composition_capability=capability,
                domain_verifier=domain_verifier,
                barrier_verifier=barrier_verifier,
            )
        except Exception as error:
            errors.append(error)
    if issuer is not None and getattr(issuer, "_claimed", False):
        try:
            issuer._rollback_activation_claim()
        except Exception as error:
            errors.append(error)
    if errors:
        raise ChildRuntimeBindingError(
            "B08 activation compensation was incomplete"
        ) from errors[0]
    staging.clear()


@dataclass(frozen=True)
class _ChildRuntimeRetirementComponents:
    binding: ChildRuntimeBinding
    issuer: object
    adapter: object
    raw_runtime_port: _WorkbenchChildRuntimeBase
    capability: object
    budget_governor: BudgetGovernor
    child_closure_verifier: object
    unpublished_child_verifier: object
    dispatch_verifier: object
    usage_verifier: object
    domain_verifier: object
    barrier_verifier: object


def _child_runtime_retirement_components(
    kernel: object,
    *,
    retirement_capability: object,
    runtime_retired: bool,
) -> _ChildRuntimeRetirementComponents:
    validate = getattr(
        kernel,
        "_validate_terminal_retirement_capability",
        None,
    )
    if not callable(validate):
        raise ChildRuntimeBindingError("B08 retirement lacks kernel authority")
    validate(retirement_capability, component="child")
    binding = getattr(kernel, "_child_runtime_binding", None)
    issuer = getattr(kernel, "_child_runtime_issuer", None)
    adapter = getattr(binding, "_runtime_port", None)
    raw_runtime_port = getattr(adapter, "_raw_port", None)
    lifecycle = getattr(getattr(kernel, "composition", None), "lifecycle", None)
    budget_governor = getattr(
        getattr(kernel, "composition", None),
        "budget_governor",
        None,
    )
    capability = getattr(
        getattr(binding, "_controller", None),
        "_production_composition_capability",
        None,
    )
    budget_verifier = getattr(budget_governor, "_production_verifier", None)
    extension = getattr(budget_verifier, "_b08_extension", None)
    domain_verifier = getattr(binding, "_domain_verifier", None)
    barrier_verifier = getattr(
        lifecycle,
        "_barrier_evidence_verifiers",
        {},
    ).get("child")
    staging = getattr(kernel, "_child_runtime_staging", None)
    runtime = getattr(raw_runtime_port, "_runtime", None)
    runtime_ownership_is_exact = (
        _v2_owned_runtime_is_unclaimed(runtime)
        if runtime_retired and type(runtime) is WorkbenchRuntime
        else _v2_owned_runtime_owner_is_exact(
            runtime,
            kernel,
            raw_runtime_port,
            "child",
        )
        if type(runtime) is WorkbenchRuntime
        else False
    )
    if (
        type(binding) is not ChildRuntimeBinding
        or not binding._production_binding_is_exact(require_runtime_running=False)
        or issuer is not getattr(binding, "_kernel_issuer", None)
        or not isinstance(raw_runtime_port, _WorkbenchChildRuntimeBase)
        or raw_runtime_port._production_kernel is not kernel
        or not raw_runtime_port._runtime_ingress_bound
        or getattr(runtime, "_v2_child_runtime_owner", None) is not _RUNTIME_OWNER
        or not runtime_ownership_is_exact
        or type(staging) is not dict
        or bool(staging)
        or type(budget_governor) is not BudgetGovernor
        or extension is None
        or not extension.ready(reader=lifecycle)
        or extension.child_closure is None
        or extension.unpublished_child is None
        or extension.dispatch is None
        or extension.usage is None
        or getattr(lifecycle, "_domain_mutation_verifiers", {}).get(
            CHILD_CONTROLLER_AUTHORITY_REF
        )
        is not domain_verifier
        or barrier_verifier is None
        or not callable(getattr(kernel, "_retire_child_runtime_binding", None))
    ):
        raise ChildRuntimeBindingError(
            "B08 terminal retirement graph is foreign or incomplete"
        )
    return _ChildRuntimeRetirementComponents(
        binding=binding,
        issuer=issuer,
        adapter=adapter,
        raw_runtime_port=raw_runtime_port,
        capability=capability,
        budget_governor=budget_governor,
        child_closure_verifier=extension.child_closure,
        unpublished_child_verifier=extension.unpublished_child,
        dispatch_verifier=extension.dispatch,
        usage_verifier=extension.usage,
        domain_verifier=domain_verifier,
        barrier_verifier=barrier_verifier,
    )


def _preflight_child_runtime_retirement_for_kernel(
    kernel: object,
    *,
    retirement_capability: object,
) -> None:
    """Prove the complete published B08 graph before terminal mutation."""

    _child_runtime_retirement_components(
        kernel,
        retirement_capability=retirement_capability,
        runtime_retired=False,
    )


def _retire_child_runtime_composition_for_kernel(
    kernel: object,
    *,
    retirement_capability: object,
) -> None:
    """Withdraw the B08 graph after the shared runtime retired at durable zero."""

    components = _child_runtime_retirement_components(
        kernel,
        retirement_capability=retirement_capability,
        runtime_retired=True,
    )
    components.raw_runtime_port._retire_kernel_claim(
        retirement_capability=retirement_capability,
    )
    kernel._retire_child_runtime_binding(
        components.binding,
        issuer=components.issuer,
        retirement_capability=retirement_capability,
    )
    components.budget_governor._retire_b08_authorities(
        kernel=kernel,
        retirement_capability=retirement_capability,
        composition_capability=components.capability,
        child_closure_verifier=components.child_closure_verifier,
        unpublished_child_tranche_verifier=(
            components.unpublished_child_verifier
        ),
        dispatch_binding_verifier=components.dispatch_verifier,
        usage_measurement_verifier=components.usage_verifier,
    )
    lifecycle = components.binding._lifecycle
    lifecycle._retire_child_delegation_composition(
        kernel=kernel,
        retirement_capability=retirement_capability,
        composition_capability=components.capability,
        domain_verifier=components.domain_verifier,
        barrier_verifier=components.barrier_verifier,
    )
    object.__setattr__(components.binding, "_active", False)
    if (
        components.raw_runtime_port._runtime_ingress_bound
        or getattr(
            components.raw_runtime_port._runtime,
            "_v2_child_runtime_owner",
            None,
        )
        is not None
        or getattr(kernel, "_child_runtime_binding", None) is not None
        or components.binding._active
        or getattr(
            components.budget_governor._production_verifier,
            "_b08_extension",
            None,
        )
        is not None
        or CHILD_CONTROLLER_AUTHORITY_REF
        in lifecycle._domain_mutation_verifiers
        or "child" in lifecycle._barrier_evidence_verifiers
    ):
        raise ChildRuntimeBindingError("B08 terminal retirement was incomplete")


def build_child_runtime_binding() -> ChildRuntimeBinding:
    """Return only a dormant compatibility handle; production is kernel-issued."""

    return ChildRuntimeBinding(active=False, issuer=_BINDING_ISSUER)


__all__ = [
    "CHILD_RUNTIME_RESULT_MEDIA_TYPE",
    "CanonicalChildArtifactAuthority",
    "ChildContextTooLargeError",
    "ChildRuntimeBindingError",
    "ChildRuntimeConflictError",
    "ChildRuntimeCorruptionError",
    "ChildRuntimeDormantError",
    "ChildRuntimeError",
    "ChildRuntimeRouteRegistration",
    "ManagedChildRuntimeRouteRegistry",
    "build_child_runtime_binding",
]

class WorkbenchChildRuntimePort(_WorkbenchChildRuntimeBase):
    def verify_dispatch(
        self,
        lease: ChildRuntimeLease,
        receipt: ChildDispatchReceipt,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=lease.task_execution_id,
                assignment_id=lease.assignment_id,
                expected_generation=lease.generation,
            )
            state = self._store.read(identity)
            return bool(
                state.claimed is not None
                and state.lease is not None
                and state.lease.lease == lease
                and receipt.task_execution_id == lease.task_execution_id
                and receipt.assignment_id == lease.assignment_id
                and receipt.reservation_id
                == state.claimed.launch_request.context.budget_reservation_id
                and receipt.dispatch_receipt_ref == lease.launch_receipt_ref
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    @staticmethod
    def _messages_from_input(input_payload: object) -> list[dict[str, str]]:
        if not isinstance(input_payload, Mapping):
            raise ChildRuntimeCorruptionError("Child turn input is not an object")
        messages = input_payload.get("messages")
        if not isinstance(messages, Sequence) or isinstance(messages, (str, bytes)):
            raise ChildRuntimeCorruptionError("Child turn input has no messages")
        normalized: list[dict[str, str]] = []
        for message in messages:
            if not isinstance(message, Mapping):
                raise ChildRuntimeCorruptionError("Child turn message is not an object")
            role = message.get("role")
            content = message.get("content")
            if isinstance(content, list):
                text_parts = [
                    part.get("text")
                    for part in content
                    if isinstance(part, Mapping) and part.get("type") == "text"
                ]
                asset_parts = [
                    part
                    for part in content
                    if isinstance(part, Mapping) and part.get("type") == "asset_ref"
                ]
                if (
                    len(text_parts) != 1
                    or not isinstance(text_parts[0], str)
                    or not asset_parts
                    or len(text_parts) + len(asset_parts) != len(content)
                ):
                    raise ChildRuntimeCorruptionError(
                        "Child turn media message is invalid"
                    )
                content = text_parts[0]
            if role not in {"system", "user", "assistant", "tool"} or not isinstance(content, str):
                raise ChildRuntimeCorruptionError("Child turn message is invalid")
            normalized.append({"role": role, "content": content})
        return normalized

    @staticmethod
    def _provider_response_text(provider_output: Mapping[str, object] | None) -> str:
        data = provider_output.get("data") if provider_output is not None else None
        if isinstance(data, Mapping):
            for key in ("text", "content", "message", "result"):
                candidate = data.get(key)
                if isinstance(candidate, str):
                    return candidate
        return ""

    def _rebuild_next_input(
        self,
        *,
        state: _ChildRuntimeState,
        source_turn: _ChildRuntimeTurnFact,
    ) -> dict[str, JsonValue]:
        """Rebuild a continuation from incremental durable turns.

        New turn facts do not retain another full history copy.  A compaction
        checkpoint supplies the latest bounded base; otherwise the frozen
        assignment is the base.  Legacy facts with ``next_input`` remain
        readable without rewriting their ledger.
        """

        if state.claimed is None:
            raise ChildRuntimeCorruptionError(
                "Child continuation reconstruction lacks its claim"
            )
        launch = state.claimed.launch_request
        latest_compaction = next(
            (
                item
                for item in reversed(state.compactions)
                if item.source_turn_index < source_turn.transcript.turn_index
            ),
            None,
        )
        if latest_compaction is None:
            context = launch.context
            input_payload: dict[str, JsonValue] = self._model_input(
                delegated_objective=context.delegated_objective,
                completion_contract=context.completion_contract,
                input_artifacts=context.input_artifacts,
                tools=(
                    context.input_envelope.tools
                    if context.input_envelope is not None
                    else ()
                ),
            )
            first_turn_index = 0
        else:
            input_payload = latest_compaction.next_input
            first_turn_index = latest_compaction.source_turn_index + 1
        for fact in state.turns:
            turn_index = fact.transcript.turn_index
            if turn_index < first_turn_index:
                continue
            if turn_index > source_turn.transcript.turn_index:
                break
            if fact.pending_user_message is None:
                if fact.next_input is not None:
                    input_payload = fact.next_input
                    continue
                raise ChildRuntimeCorruptionError(
                    "Child incremental turn lacks its continuation message"
                )
            messages = self._messages_from_input(input_payload)
            input_payload = {
                "messages": [
                    *messages,
                    {
                        "role": "assistant",
                        "content": fact.transcript.response_text,
                    },
                    {"role": "user", "content": fact.pending_user_message},
                ]
            }
        return input_payload

    def _current_request(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
    ) -> tuple[JobRequest, int, Literal["turn", "compaction"]]:
        if state.claimed is None:
            raise ChildRuntimeCorruptionError("Child turn lacks its durable claim")
        launch = state.claimed.launch_request
        route = state.claimed.route_registration
        if not state.turns:
            return (
                self._job_request(identity=identity, launch=launch, route=route),
                0,
                "turn",
            )
        previous = state.turns[-1]
        if (
            previous.next_job_id is None
            or previous.next_job_step_id is None
            or previous.next_request_sha256 is None
        ):
            raise ChildRuntimeCorruptionError(
                "Child turn has no next request while runtime is active"
            )
        request_kind = previous.next_request_kind or "turn"
        if request_kind == "compaction":
            checkpoint_index = len(state.compactions) + 1
            completed = next(
                (
                    item
                    for item in state.compactions
                    if item.source_turn_index == previous.transcript.turn_index
                ),
                None,
            )
            if completed is None:
                request = self._compaction_job_request(
                    identity=identity,
                    launch=launch,
                    route=route,
                    checkpoint_index=checkpoint_index,
                    source_input=(
                        previous.next_input
                        if previous.next_input is not None
                        else self._rebuild_next_input(
                            state=state,
                            source_turn=previous,
                        )
                    ),
                )
                if (
                    request.job_id != previous.next_job_id
                    or request.step_id != previous.next_job_step_id
                    or canonical_sha256(request) != previous.next_request_sha256
                ):
                    raise ChildRuntimeCorruptionError(
                        "Child compaction request changed after its durable transcript"
                    )
                return request, previous.transcript.turn_index, "compaction"
            request = self._continuation_job_request(
                identity=identity,
                launch=launch,
                route=route,
                turn_index=previous.transcript.turn_index + 1,
                input_payload=completed.next_input,
            )
            if (
                request.job_id != completed.next_job_id
                or request.step_id != completed.next_job_step_id
                or canonical_sha256(request) != completed.next_request_sha256
            ):
                raise ChildRuntimeCorruptionError(
                    "Child post-compaction request changed after its checkpoint"
                )
            return request, previous.transcript.turn_index + 1, "turn"
        next_input = (
            previous.next_input
            if previous.next_input is not None
            else self._rebuild_next_input(state=state, source_turn=previous)
        )
        request = self._continuation_job_request(
            identity=identity,
            launch=launch,
            route=route,
            turn_index=previous.transcript.turn_index + 1,
            input_payload=next_input,
        )
        if (
            request.job_id != previous.next_job_id
            or request.step_id != previous.next_job_step_id
            or canonical_sha256(request) != previous.next_request_sha256
        ):
            raise ChildRuntimeCorruptionError(
                "Child turn request changed after its durable transcript"
            )
        return request, previous.transcript.turn_index + 1, "turn"

    def _execute_child_tool(
        self,
        *,
        launch: ChildRuntimeLaunchRequest,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
        turn_index: int,
        call: ChildToolCall,
    ) -> tuple[_ChildRuntimeState, JsonValue]:
        if call.tool_ref not in launch.context.capability_subset:
            return state, {
                "ok": False,
                "error_code": "child_tool_not_authorized",
                "message": "The requested tool is not in the Child capability subset.",
            }
        executor = self._tool_executor
        if executor is None:
            raise ChildRuntimeBindingError("Child tool execution is not composed")
        attempt_basis = canonical_sha256(
            [identity.assignment_id, identity.generation, turn_index]
        )
        attempt_ref = f"child-tool-attempt-{attempt_basis[:48]}"
        existing_intents = tuple(
            item for item in state.tool_intents
            if item.intent.turn_index == turn_index
        )
        if len(existing_intents) > 1:
            raise ChildRuntimeCorruptionError("Child turn owns multiple tool intents")
        if existing_intents:
            intent_fact = existing_intents[0]
            if intent_fact.intent.call != call:
                raise ChildRuntimeCorruptionError("Child tool intent changed during recovery")
        else:
            view = self._lifecycle.read_lifecycle_view(identity.execution_id)
            intent = ChildToolIntent(
                task_execution_id=identity.execution_id,
                assignment_id=identity.assignment_id,
                runtime_generation=identity.generation,
                task_generation=view.generation,
                turn_index=turn_index,
                child_identity=launch.context.child_identity,
                step_id=f"child-tool-step-{attempt_basis[:48]}",
                attempt_ref=attempt_ref,
                call=call,
                capability_subset=tuple(sorted(launch.context.capability_subset)),
                input_artifacts=launch.context.input_artifacts,
                requested_at_unix_ms=self._time.read_current_time_unix_ms(
                    identity.execution_id
                ),
            )
            intent_fact = _create_fact(
                _ChildRuntimeToolIntentFact,
                {"identity": identity, "intent": intent},
            )
            state = self._store.append_fenced(
                identity,
                event_type=_TOOL_INTENT_RECORDED_EVENT,
                fact=intent_fact,
                occurred_at_unix_ms=intent.requested_at_unix_ms,
                idempotency_suffix=f"tool-intent-{turn_index}",
                artifact_refs=intent.input_artifacts,
            )
        existing_results = tuple(
            item for item in state.tool_results
            if item.turn_index == turn_index
        )
        if len(existing_results) > 1:
            raise ChildRuntimeCorruptionError("Child turn owns multiple tool results")
        if existing_results:
            result_fact = existing_results[0]
            if result_fact.attempt_ref != intent_fact.intent.attempt_ref:
                raise ChildRuntimeCorruptionError("Child tool result changed Attempt")
            return state, result_fact.model_result
        try:
            result = executor.execute(intent=intent_fact.intent)
            if isinstance(result, WorkbenchV2Contract):
                result = result.model_dump(mode="json")
            result = json.loads(canonical_json_bytes(result))
        except Exception:
            result = {
                "ok": False,
                "error_code": "child_tool_execution_failed",
                "message": "The authorized Child tool call failed.",
            }
        result_fact = _create_fact(
            _ChildRuntimeToolResultFact,
            {
                "identity": identity,
                "turn_index": turn_index,
                "attempt_ref": intent_fact.intent.attempt_ref,
                "model_result": result,
            },
        )
        state = self._store.append_fenced(
            identity,
            event_type=_TOOL_RESULT_RECORDED_EVENT,
            fact=result_fact,
            occurred_at_unix_ms=self._time.read_current_time_unix_ms(
                identity.execution_id
            ),
            idempotency_suffix=f"tool-result-{turn_index}",
        )
        return state, result

    def _record_turn_fenced(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
        request: JobRequest,
        turn_index: int,
        provider_output: Mapping[str, object] | None,
        turn: ChildTurn | None,
        protocol_error: ChildTurnProtocolError | None = None,
        next_user_message: str | None = None,
        tool_result: JsonValue | None = None,
    ) -> _ChildRuntimeState:
        if state.claimed is None:
            raise ChildRuntimeCorruptionError("Child transcript lacks its claim")
        request_input = request.model_dump(mode="json").get("input")
        if not isinstance(request_input, Mapping):
            raise ChildRuntimeCorruptionError("Child transcript request input is invalid")
        request_input = dict(request_input)
        messages = self._messages_from_input(request_input)
        response_text = self._provider_response_text(provider_output)
        correction = (
            child_turn_correction_message(protocol_error)
            if protocol_error is not None
            else None
        )
        tool_ref = (
            turn.tool_call.tool_ref
            if turn is not None
            and turn.action is ChildTurnAction.TOOL_CALL
            and turn.tool_call is not None
            else None
        )
        durable_messages = messages if turn_index == 0 else messages[-2:]
        transcript = ChildTurnTranscript(
            turn_index=turn_index,
            request_job_id=request.job_id,
            request_step_id=request.step_id,
            request_sha256=canonical_sha256(request),
            request_messages=tuple(durable_messages),
            response_text=response_text,
            action=None if turn is None else turn.action,
            tool_ref=tool_ref,
            tool_result=tool_result,
            correction=correction,
        )
        next_job_id = next_job_step_id = next_request_sha256 = None
        next_input: dict[str, JsonValue] | None = None
        next_request_kind: Literal["turn", "compaction"] | None = None
        pending_user_message: str | None = None
        if next_user_message is not None:
            pending_user_message = next_user_message
            next_messages = [
                *messages,
                {"role": "assistant", "content": response_text},
                {"role": "user", "content": next_user_message},
            ]
            next_input = {"messages": next_messages}
            envelope = state.claimed.launch_request.context.input_envelope
            estimated_tokens = estimate_provider_neutral_context_tokens_from_size(
                len(canonical_json_bytes(next_input))
            )
            compact = bool(
                envelope is not None
                and estimated_tokens
                >= envelope.context_limit.compaction_trigger_tokens
            )
            if compact:
                next_request_kind = "compaction"
                checkpoint_index = len(state.compactions) + 1
                next_request = self._compaction_job_request(
                    identity=identity,
                    launch=state.claimed.launch_request,
                    route=state.claimed.route_registration,
                    checkpoint_index=checkpoint_index,
                    source_input=next_input,
                )
            else:
                next_request_kind = "turn"
                next_request = self._continuation_job_request(
                    identity=identity,
                    launch=state.claimed.launch_request,
                    route=state.claimed.route_registration,
                    turn_index=turn_index + 1,
                    input_payload=next_input,
                )
            next_job_id = next_request.job_id
            next_job_step_id = next_request.step_id
            next_request_sha256 = canonical_sha256(next_request)
        values = {
            "identity": identity,
            "transcript": transcript,
            "request_input": {"messages": durable_messages},
            "request_sha256": canonical_sha256(request),
            "response_output": provider_output,
            "turn": turn,
            "protocol_error": None if protocol_error is None else protocol_error.code,
            "next_job_id": next_job_id,
            "next_job_step_id": next_job_step_id,
            # New facts retain only the incremental exchange. The exact next
            # request is rebuilt and checked against this durable hash.
            "next_input": None,
            "next_request_sha256": next_request_sha256,
            "next_request_kind": next_request_kind,
            "pending_user_message": pending_user_message,
        }
        fact = _create_fact(_ChildRuntimeTurnFact, values)
        return self._store.append_fenced(
            identity,
            event_type=_TURN_RECORDED_EVENT,
            fact=fact,
            occurred_at_unix_ms=self._time.read_current_time_unix_ms(
                identity.execution_id
            ),
            idempotency_suffix=f"turn-{turn_index}",
        )

    def _record_compaction_fenced(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
        request: JobRequest,
        provider_output: Mapping[str, object] | None,
    ) -> _ChildRuntimeState:
        if state.claimed is None or not state.turns:
            raise ChildRuntimeCorruptionError(
                "Child compaction lacks its durable assignment turn"
            )
        source_turn = state.turns[-1]
        if (
            (source_turn.next_request_kind or "turn") != "compaction"
            or source_turn.pending_user_message is None
            or source_turn.next_request_sha256 != canonical_sha256(request)
        ):
            raise ChildRuntimeCorruptionError(
                "Child compaction is not bound to its source turn"
            )
        note = self._provider_response_text(provider_output).strip()
        if not note:
            raise ChildRuntimeConflictError(
                "Child provider returned an invalid rolling note"
            )
        launch = state.claimed.launch_request
        context = launch.context
        bounded = self._model_input(
            delegated_objective=context.delegated_objective,
            completion_contract=context.completion_contract,
            input_artifacts=context.input_artifacts,
            tools=(
                context.input_envelope.tools
                if context.input_envelope is not None
                else ()
            ),
        )
        messages = self._messages_from_input(bounded)
        next_input: dict[str, JsonValue] = {
            "messages": [
                *messages,
                {
                    "role": "user",
                    "content": (
                        "Use this model-written rolling handoff note as the complete "
                        "history before the current checkpoint:\n" + note
                    ),
                },
                {
                    "role": "user",
                    "content": (
                        "Continue the same assignment from the rolling handoff note. "
                        "Return the next action as one JSON object."
                    ),
                },
            ]
        }
        next_request = self._continuation_job_request(
            identity=identity,
            launch=launch,
            route=state.claimed.route_registration,
            turn_index=source_turn.transcript.turn_index + 1,
            input_payload=next_input,
        )
        checkpoint_index = len(state.compactions) + 1
        values = {
            "identity": identity,
            "checkpoint_index": checkpoint_index,
            "source_turn_index": source_turn.transcript.turn_index,
            "source_request_sha256": canonical_sha256(request),
            "next_job_id": next_request.job_id,
            "next_job_step_id": next_request.step_id,
            "next_input": next_input,
            "next_request_sha256": canonical_sha256(next_request),
        }
        fact = _create_fact(_ChildRuntimeCompactionFact, values)
        return self._store.append_fenced(
            identity,
            event_type=_COMPACTION_RECORDED_EVENT,
            fact=fact,
            occurred_at_unix_ms=self._time.read_current_time_unix_ms(
                identity.execution_id
            ),
            idempotency_suffix=f"compaction-{checkpoint_index}",
        )

    def _materialize_terminal_fenced(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
        payload: Mapping[str, object],
        child_turn: ChildTurn | None = None,
    ) -> _ChildRuntimeState:
        if state.terminal is not None:
            return state
        if state.claimed is None or state.physical_start is None or state.lease is None:
            raise ChildRuntimeCorruptionError(
                "Child terminal result lacks its durable launch"
            )
        runtime_state = payload.get("state")
        if runtime_state not in {"succeeded", "failed"}:
            raise ChildRuntimeConflictError(
                "only a terminal WorkbenchRuntime result can be materialized"
            )
        raw_output = payload.get("output")
        provider_output: Mapping[str, object] | None = None
        protocol_failure = False
        response_length_failure = False
        if runtime_state == "succeeded":
            provider_output = _canonical_provider_output(raw_output)
            protocol_failure = provider_output is None
            data = raw_output.get("data") if isinstance(raw_output, Mapping) else None
            response_length_failure = bool(
                isinstance(data, Mapping) and data.get("finish_reason") == "length"
            )
            if response_length_failure:
                provider_output = None
        child_turn_failed = (
            child_turn is not None
            and child_turn.action is ChildTurnAction.FAIL
        )
        error_code = (
            "llm.provider_response_length_exceeded"
            if response_length_failure
            else (
                "child_provider_protocol_failed"
                if protocol_failure
                else (
                    "child_agent_failed"
                    if child_turn_failed
                    else (
                        None
                        if runtime_state == "succeeded"
                        else _safe_error_code(payload.get("error"))
                    )
                )
            )
        )
        completed_at_unix_ms = max(
            self._time.read_current_time_unix_ms(identity.execution_id),
            state.physical_start.started_at_unix_ms,
        )
        canonical_payload: dict[str, object] = {
            "schema_version": "1.0",
            "task_execution_id": identity.execution_id,
            "assignment_id": identity.assignment_id,
            "runtime_generation": identity.generation,
            "runtime_state": (
                "failed"
                if protocol_failure or response_length_failure or child_turn_failed
                else runtime_state
            ),
            "provider_output": provider_output,
            "failure_code": error_code,
            "physical_start_ref": state.physical_start.physical_start_ref,
            "completed_at_unix_ms": completed_at_unix_ms,
        }
        if child_turn is not None:
            canonical_payload["child_turn"] = child_turn.model_dump(mode="json")
        if state.turns:
            canonical_payload["transcript"] = [
                item.transcript.model_dump(mode="json") for item in state.turns
            ]
        method = state.claimed.measurement_method_ref
        if method is not None:
            canonical_payload["measurement_method_ref"] = method
        encoded = canonical_json_bytes(canonical_payload)
        artifact = self.task_store.put_artifact(
            identity.execution_id,
            encoded,
            media_type=CHILD_RUNTIME_RESULT_MEDIA_TYPE,
        )
        if self.task_store.read_artifact(identity.execution_id, artifact) != encoded:
            raise ChildRuntimeCorruptionError(
                "canonical Child result artifact could not be verified"
            )
        measured = (
            self._runtime_measurement(
                state=state, measured_at_unix_ms=completed_at_unix_ms,
                artifacts=(artifact,),
            )
            if method is not None else None
        )
        budget = (
            BudgetVector(**measured.known_values()) if measured is not None
            else None
        )
        outcome_unknown = measured is None and budget is None
        usage_unknown = outcome_unknown or bool(
            measured is not None and measured.unknown_dimensions()
        )
        terminal_ref = f"child-terminal-{identity.identity_sha256[:48]}"
        responsibility_refs = (
            ((terminal_ref if measured is not None else
              f"child-usage-unknown-{identity.identity_sha256[:48]}"),)
            if usage_unknown
            else ()
        )
        failed = (
            runtime_state == "failed"
            or protocol_failure
            or response_length_failure
            or (
                child_turn is not None
                and child_turn.action is ChildTurnAction.FAIL
            )
        )
        conclusion = (
            child_turn.result
            if child_turn is not None
            and child_turn.action is ChildTurnAction.COMPLETE
            and child_turn.result is not None
            else (
                child_turn.error
                if child_turn is not None
                and child_turn.action is ChildTurnAction.FAIL
                and child_turn.error is not None
                else _conclusion(
                    provider_output,
                    failed=failed,
                    failure_code=error_code,
                )
            )
        )
        report = ChildCompletionReport(
            task_execution_id=identity.execution_id,
            assignment_id=identity.assignment_id,
            child_identity=state.lease.lease.child_identity,
            runtime_generation=identity.generation,
            runtime_session_id=state.lease.lease.session_id,
            completion_source=ChildCompletionSource.CHILD_RUNTIME,
            source_receipt_ref=terminal_ref,
            terminal_disposition=(
                ChildWorkDisposition.FAILED
                if failed
                else ChildWorkDisposition.COMPLETED
            ),
            report_missing=False,
            conclusion_summary=conclusion,
            evidence=(
                ProvenanceRef(
                    provenance_ref=(
                        f"child-provenance-{identity.identity_sha256[:48]}"
                    ),
                    source_kind=ProvenanceSourceKind.CHILD,
                    source_ref=terminal_ref,
                    content_sha256=artifact.sha256,
                    acquired_at_unix_ms=completed_at_unix_ms,
                ),
            ),
            artifacts=(artifact,),
            budget_consumed=budget or BudgetVector(),
            budget_refunded=BudgetVector(),
            measured_usage=measured,
            measurement_method_ref=method,
            unresolved_items=(
                ("Child framework usage could not be measured durably.",)
                if usage_unknown
                else ()
            ),
            effects=(),
            outcome_unknown=outcome_unknown,
            responsibility_receipt_refs=responsibility_refs,
            reported_at_unix_ms=completed_at_unix_ms,
        )
        terminal_values = {
            "identity": identity,
            "claimed_fact_sha256": canonical_sha256(state.claimed),
            "physical_start_fact_sha256": canonical_sha256(
                state.physical_start
            ),
            "result_artifact": artifact,
            "runtime_state": "failed" if failed else "succeeded",
            "report": report,
            "terminal_ref": terminal_ref,
        }
        terminal = _create_fact(_ChildRuntimeTerminalFact, terminal_values)
        return self._store.append_fenced(
            identity,
            event_type=_TERMINAL_EVENT,
            fact=terminal,
            occurred_at_unix_ms=report.reported_at_unix_ms,
            idempotency_suffix="terminal",
            artifact_refs=(artifact,),
        )

    def _observation_fenced(
        self,
        *,
        identity: _ChildRuntimeIdentity,
        state: _ChildRuntimeState,
        observation_state: ChildRuntimeObservationState,
        session_id: str | None,
    ) -> ChildRuntimeObservation:
        state_basis = canonical_sha256(
            {
                "claimed": (
                    None if state.claimed is None else canonical_sha256(state.claimed)
                ),
                "physical": (
                    None
                    if state.physical_start is None
                    else canonical_sha256(state.physical_start)
                ),
                "lease": None if state.lease is None else canonical_sha256(state.lease),
                "terminal": (
                    None if state.terminal is None else canonical_sha256(state.terminal)
                ),
                "turns": [canonical_sha256(item) for item in state.turns],
                "state": observation_state.value,
            }
        )
        receipt_ref = (
            f"child-observation-{identity.identity_sha256[:32]}-{state_basis[:16]}"
        )
        existing = next(
            (
                item.observation
                for item in state.observations
                if item.observation.observation_receipt_ref == receipt_ref
            ),
            None,
        )
        if existing is not None:
            return existing
        now = self._time.read_current_time_unix_ms(identity.execution_id)
        observation = ChildRuntimeObservation(
            task_execution_id=identity.execution_id,
            assignment_id=identity.assignment_id,
            state=observation_state,
            generation=identity.generation,
            session_id=session_id,
            observation_receipt_ref=receipt_ref,
            observed_at_unix_ms=now,
        )
        values = {"identity": identity, "observation": observation}
        fact = _create_fact(_ChildRuntimeObservationFact, values)
        updated = self._store.append_fenced(
            identity,
            event_type=_OBSERVED_EVENT,
            fact=fact,
            occurred_at_unix_ms=now,
            idempotency_suffix=f"observed-{state_basis[:16]}",
        )
        durable = next(
            item.observation
            for item in updated.observations
            if item.observation.observation_receipt_ref == receipt_ref
        )
        return durable

    def observe(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> ChildRuntimeObservation:
        self._assert_binding()
        identity = self._identity(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            expected_generation=expected_generation,
        )
        with self._store.execution_guard(identity):
            state = self._store._read_fenced(identity)
            if state.terminal is not None:
                self._consume_terminal_from_state(identity=identity, state=state)
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.TERMINAL,
                    session_id=state.terminal.report.runtime_session_id,
                )
            if state.lease is None or state.claimed is None:
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.MISSING,
                    session_id=None,
                )
            try:
                request, turn_index, request_kind = self._current_request(
                    identity=identity,
                    state=state,
                )
            except ChildRuntimeError:
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.MISSING,
                    session_id=state.lease.lease.session_id,
                )
            # A recorded continuation is the durable replay point.  Submit it
            # again when recovery stopped between the transcript commit and the
            # provider call; WorkbenchRuntime's request key makes this idempotent.
            if state.turns:
                try:
                    self._runtime_call(
                        "submit",
                        request,
                        submit_identity=identity,
                    )
                except Exception:
                    pass
            try:
                payload = self._runtime_call(
                    "poll",
                    request.job_id,
                    request.step_id,
                )
            except Exception:
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.MISSING,
                    session_id=state.lease.lease.session_id,
                )
            runtime_state = payload.get("state")
            if runtime_state == "pending":
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.ACTIVE,
                    session_id=state.lease.lease.session_id,
                )
            if runtime_state in {"succeeded", "failed"}:
                if runtime_state == "failed":
                    state = self._materialize_terminal_fenced(
                        identity=identity,
                        state=state,
                        payload=payload,
                    )
                    self._consume_runtime_terminal(request)
                    assert state.terminal is not None
                    return self._observation_fenced(
                        identity=identity,
                        state=state,
                        observation_state=ChildRuntimeObservationState.TERMINAL,
                        session_id=state.terminal.report.runtime_session_id,
                    )
                provider_output = _canonical_provider_output(payload.get("output"))
                if request_kind == "compaction":
                    try:
                        state = self._record_compaction_fenced(
                            identity=identity,
                            state=state,
                            request=request,
                            provider_output=provider_output,
                        )
                        self._consume_runtime_terminal(request)
                    except ChildRuntimeError as error:
                        state = self._materialize_terminal_fenced(
                            identity=identity,
                            state=state,
                            payload={
                                "state": "failed",
                                "output": payload.get("output"),
                                "error": {"code": error.code, "message": str(error)},
                            },
                        )
                        self._consume_runtime_terminal(request)
                        assert state.terminal is not None
                        return self._observation_fenced(
                            identity=identity,
                            state=state,
                            observation_state=ChildRuntimeObservationState.TERMINAL,
                            session_id=state.terminal.report.runtime_session_id,
                        )
                    try:
                        next_request, _, _ = self._current_request(
                            identity=identity,
                            state=state,
                        )
                        self._runtime_call(
                            "submit",
                            next_request,
                            submit_identity=identity,
                        )
                    except Exception:
                        pass
                    return self._observation_fenced(
                        identity=identity,
                        state=state,
                        observation_state=ChildRuntimeObservationState.ACTIVE,
                        session_id=state.lease.lease.session_id,
                    )
                try:
                    turn = parse_child_turn(provider_output)
                except ChildTurnProtocolError as error:
                    try:
                        state = self._record_turn_fenced(
                            identity=identity,
                            state=state,
                            request=request,
                            turn_index=turn_index,
                            provider_output=provider_output,
                            turn=None,
                            protocol_error=error,
                            next_user_message=child_turn_correction_message(error),
                        )
                        self._consume_runtime_terminal(request)
                    except ChildContextTooLargeError:
                        state = self._record_turn_fenced(
                            identity=identity,
                            state=state,
                            request=request,
                            turn_index=turn_index,
                            provider_output=provider_output,
                            turn=None,
                            protocol_error=error,
                        )
                        state = self._materialize_terminal_fenced(
                            identity=identity,
                            state=state,
                            payload={
                                "state": "failed",
                                "output": payload.get("output"),
                                "error": {"code": "child_turn_protocol_invalid"},
                            },
                        )
                        self._consume_runtime_terminal(request)
                        assert state.terminal is not None
                        return self._observation_fenced(
                            identity=identity,
                            state=state,
                            observation_state=ChildRuntimeObservationState.TERMINAL,
                            session_id=state.terminal.report.runtime_session_id,
                        )
                    try:
                        next_request, _, _ = self._current_request(
                            identity=identity,
                            state=state,
                        )
                        self._runtime_call(
                            "submit",
                            next_request,
                            submit_identity=identity,
                        )
                    except Exception:
                        pass
                    return self._observation_fenced(
                        identity=identity,
                        state=state,
                        observation_state=ChildRuntimeObservationState.ACTIVE,
                        session_id=state.lease.lease.session_id,
                    )

                next_user_message: str | None = None
                tool_result: JsonValue | None = None
                if turn.action is ChildTurnAction.CONTINUE:
                    next_user_message = (
                        "Continue the same finite assignment. Your progress note was: "
                        f"{turn.message}\nReturn the next action as one JSON object."
                    )
                elif turn.action is ChildTurnAction.TOOL_CALL:
                    assert turn.tool_call is not None
                    state, tool_result = self._execute_child_tool(
                        launch=state.claimed.launch_request,
                        identity=identity,
                        state=state,
                        turn_index=turn_index,
                        call=turn.tool_call,
                    )
                    next_user_message = (
                        f"Tool result for {turn.tool_call.tool_ref}: "
                        f"{canonical_json_bytes(tool_result).decode('utf-8')}\n"
                        "A tool error ends that call, not this assignment. Read tool_feedback "
                        "and decide whether to retry, use another method, continue, or report "
                        "that you cannot finish. Never repeat an uncertain effect blindly. "
                        "Return the next action as one JSON object."
                    )
                try:
                    state = self._record_turn_fenced(
                        identity=identity,
                        state=state,
                        request=request,
                        turn_index=turn_index,
                        provider_output=provider_output,
                        turn=turn,
                        next_user_message=next_user_message,
                        tool_result=tool_result,
                    )
                except ChildContextTooLargeError:
                    # The configured context boundary is the only Child width
                    # guard.  Preserve the response, then close with an
                    # actionable framework error rather than inventing a plan.
                    state = self._record_turn_fenced(
                        identity=identity,
                        state=state,
                        request=request,
                        turn_index=turn_index,
                        provider_output=provider_output,
                        turn=turn,
                        tool_result=tool_result,
                    )
                    state = self._materialize_terminal_fenced(
                        identity=identity,
                        state=state,
                        payload={
                            "state": "failed",
                            "output": payload.get("output"),
                            "error": {"code": "child_context_too_large"},
                        },
                    )
                    self._consume_runtime_terminal(request)
                    assert state.terminal is not None
                    return self._observation_fenced(
                        identity=identity,
                        state=state,
                        observation_state=ChildRuntimeObservationState.TERMINAL,
                        session_id=state.terminal.report.runtime_session_id,
                    )
                if turn.action in {
                    ChildTurnAction.COMPLETE,
                    ChildTurnAction.FAIL,
                }:
                    state = self._materialize_terminal_fenced(
                        identity=identity,
                        state=state,
                        payload=payload,
                        child_turn=turn,
                    )
                    self._consume_runtime_terminal(request)
                    assert state.terminal is not None
                    return self._observation_fenced(
                        identity=identity,
                        state=state,
                        observation_state=ChildRuntimeObservationState.TERMINAL,
                        session_id=state.terminal.report.runtime_session_id,
                    )
                self._consume_runtime_terminal(request)
                try:
                    next_request, _, _ = self._current_request(
                        identity=identity,
                        state=state,
                    )
                    self._runtime_call(
                        "submit",
                        next_request,
                        submit_identity=identity,
                    )
                except ChildRuntimeError:
                    raise
                except Exception:
                    pass
                return self._observation_fenced(
                    identity=identity,
                    state=state,
                    observation_state=ChildRuntimeObservationState.ACTIVE,
                    session_id=state.lease.lease.session_id,
                )
            return self._observation_fenced(
                identity=identity,
                state=state,
                observation_state=ChildRuntimeObservationState.MISSING,
                session_id=state.lease.lease.session_id,
            )

    def terminal_report(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> ChildCompletionReport | None:
        identity = self._identity(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            expected_generation=expected_generation,
        )
        state = self._store.read(identity)
        return None if state.terminal is None else state.terminal.report

    def verify_completion(self, report: ChildCompletionReport) -> bool:
        try:
            self._assert_binding()
            if (
                type(report) is not ChildCompletionReport
                or report.runtime_generation < 1
                or report.completion_source
                is not ChildCompletionSource.CHILD_RUNTIME
                or not self._artifacts.verify_report(report)
            ):
                return False
            identity = self._identity(
                task_execution_id=report.task_execution_id,
                assignment_id=report.assignment_id,
                expected_generation=report.runtime_generation,
            )
            state = self._store.read(identity)
            return bool(
                state.terminal is not None
                and state.terminal.report == report
                and state.terminal.result_artifact in report.artifacts
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    def verify_observation(
        self,
        observation: ChildRuntimeObservation,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                expected_generation=expected_generation,
            )
            state = self._store.read(identity)
            return any(
                item.observation == observation for item in state.observations
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    def cancel(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> ChildRuntimeCancelReceipt:
        self._assert_binding()
        identity = self._identity(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            expected_generation=expected_generation,
        )
        with self._store.execution_guard(identity):
            state = self._store._read_fenced(identity)
            existing = state.cancellations[-1].receipt if state.cancellations else None
            if existing is not None:
                if existing.session_id != session_id:
                    raise ChildRuntimeConflictError(
                        "Child cancellation session changed"
                    )
                if not existing.outcome_known and state.terminal is None:
                    try:
                        request, _, _ = self._current_request(
                            identity=identity,
                            state=state,
                        )
                        payload = self._runtime_call(
                            "poll",
                            request.job_id,
                            request.step_id,
                        )
                        if payload.get("state") not in {
                            "succeeded", "failed", "cancelled",
                        }:
                            payload = self._runtime_call(
                                "cancel",
                                request.job_id,
                                request.step_id,
                            )
                            payload = self._wait_for_runtime_terminal(
                                job_id=request.job_id,
                                step_id=request.step_id,
                                initial=payload,
                            )
                        if payload.get("state") in {"succeeded", "failed"}:
                            state = self._materialize_terminal_fenced(
                                identity=identity,
                                state=state,
                                payload=payload,
                            )
                        if payload.get("state") in {
                            "succeeded", "failed", "cancelled",
                        }:
                            self._consume_durable_session_terminals(
                                identity=identity,
                                state=state,
                            )
                    except Exception:
                        pass
                elif existing.outcome_known or state.terminal is not None:
                    self._consume_terminal_from_state(
                        identity=identity,
                        state=state,
                    )
                return existing
            if state.lease is None or state.lease.lease.session_id != session_id:
                raise ChildRuntimeConflictError(
                    "Child cancellation lacks its exact runtime lease"
                )
            target_job_id = state.claimed.job_id if state.claimed is not None else ""
            target_step_id = (
                state.claimed.job_step_id if state.claimed is not None else ""
            )
            if state.turns:
                try:
                    current_request, _, _ = self._current_request(
                        identity=identity,
                        state=state,
                    )
                    target_job_id = current_request.job_id
                    target_step_id = current_request.step_id
                except ChildRuntimeError:
                    pass
            known = False
            responsibility: str | None = None
            try:
                before = self._runtime_call(
                    "poll",
                    target_job_id,
                    target_step_id,
                )
                if before.get("state") in {"succeeded", "failed"}:
                    state = self._materialize_terminal_fenced(
                        identity=identity, state=state, payload=before,
                    )
                was_terminal = before.get("state") in {
                    "succeeded",
                    "failed",
                    "cancelled",
                }
                payload = (
                    before
                    if was_terminal
                    else self._runtime_call(
                        "cancel",
                        target_job_id,
                        target_step_id,
                    )
                )
                if payload.get("state") not in {
                    "succeeded", "failed", "cancelled",
                }:
                    payload = self._wait_for_runtime_terminal(
                        job_id=target_job_id,
                        step_id=target_step_id,
                        initial=payload,
                    )
                if payload.get("state") in {"succeeded", "failed"}:
                    state = self._materialize_terminal_fenced(
                        identity=identity, state=state, payload=payload,
                    )
                known = bool(
                    payload.get("state") == "cancelled"
                    and payload.get("resources_released") is True
                )
                if not known:
                    responsibility = (
                        f"child-cancel-unknown-{identity.identity_sha256[:48]}"
                    )
            except Exception:
                responsibility = (
                    f"child-cancel-unknown-{identity.identity_sha256[:48]}"
                )
            now = self._time.read_current_time_unix_ms(identity.execution_id)
            receipt = ChildRuntimeCancelReceipt(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                generation=expected_generation,
                session_id=session_id,
                cancel_receipt_ref=(
                    f"child-cancel-{identity.identity_sha256[:48]}"
                ),
                outcome_known=known,
                responsibility_receipt_ref=responsibility,
                cancelled_at_unix_ms=now,
            )
            values = {"identity": identity, "receipt": receipt}
            fact = _create_fact(_ChildRuntimeCancelFact, values)
            updated = self._store.append_fenced(
                identity,
                event_type=_CANCELLED_EVENT,
                fact=fact,
                occurred_at_unix_ms=now,
                idempotency_suffix="cancelled",
            )
            if known or state.terminal is not None:
                self._consume_terminal_from_state(
                    identity=identity,
                    state=state,
                )
            return updated.cancellations[-1].receipt

    def verify_cancel(
        self,
        receipt: ChildRuntimeCancelReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                expected_generation=expected_generation,
            )
            state = self._store.read(identity)
            return bool(
                receipt.session_id == session_id
                and any(item.receipt == receipt for item in state.cancellations)
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    def _verify_launch_abort(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=receipt.task_execution_id,
                assignment_id=receipt.assignment_id,
                expected_generation=receipt.attempted_generation,
            )
            state = self._store.read(identity)
            return bool(
                state.physical_start is None
                and state.launch_aborted is not None
                and state.launch_aborted.receipt == receipt
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    @staticmethod
    def _durable_outcome_is_known(state: _ChildRuntimeState) -> bool:
        """Derive execution knowledge only from canonical runtime facts."""

        return bool(
            state.launch_aborted is not None
            or state.terminal is not None
            or any(
                item.receipt.outcome_known
                for item in state.cancellations
            )
        )

    def _cleanup_launch_abort(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
    ) -> ChildRuntimeCleanupReceipt:
        self._assert_binding()
        identity = self._identity(
            task_execution_id=receipt.task_execution_id,
            assignment_id=receipt.assignment_id,
            expected_generation=receipt.attempted_generation,
        )
        with self._store.execution_guard(identity):
            state = self._store._read_fenced(identity)
            if (
                state.physical_start is not None
                or state.launch_aborted is None
                or state.launch_aborted.receipt != receipt
            ):
                raise ChildRuntimeConflictError(
                    "Child not-executed cleanup lacks its exact launch abort"
                )
            outcome_known = self._durable_outcome_is_known(state)
            if not outcome_known:
                raise ChildRuntimeCorruptionError(
                    "Child launch-abort cleanup lost its durable outcome fact"
                )
            if state.cleanups:
                existing = state.cleanups[-1].receipt
                if (
                    existing.generation != 0
                    or existing.session_id is not None
                    or not existing.runtime_absent
                    or existing.outcome_known != outcome_known
                    or existing.responsibility_receipt_ref is not None
                ):
                    raise ChildRuntimeConflictError(
                        "Child launch-abort cleanup changed"
                    )
                return existing
            method = (
                state.claimed.measurement_method_ref
                if state.claimed is not None else None
            )
            measured = (
                self._runtime_measurement(
                    state=state, measured_at_unix_ms=receipt.aborted_at_unix_ms,
                )
                if method is not None else None
            )
            cleanup = ChildRuntimeCleanupReceipt(
                task_execution_id=receipt.task_execution_id,
                assignment_id=receipt.assignment_id,
                generation=0,
                session_id=None,
                cleanup_receipt_ref=(
                    f"child-cleanup-not-executed-{identity.identity_sha256[:40]}"
                ),
                runtime_absent=True,
                outcome_known=outcome_known,
                responsibility_receipt_ref=None,
                cleaned_at_unix_ms=receipt.aborted_at_unix_ms,
                measured_usage=measured,
                measurement_method_ref=method,
            )
            fact = _create_fact(
                _ChildRuntimeCleanupFact,
                {
                    "identity": identity,
                    "receipt": cleanup,
                    "attempt": 1,
                },
            )
            updated = self._store.append_fenced(
                identity,
                event_type=_CLEANED_EVENT,
                fact=fact,
                occurred_at_unix_ms=cleanup.cleaned_at_unix_ms,
                idempotency_suffix="cleaned-not-executed",
            )
            return updated.cleanups[-1].receipt

    def _verify_launch_abort_cleanup(
        self,
        cleanup: ChildRuntimeCleanupReceipt,
        receipt: ChildRuntimeLaunchAbortReceipt,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=receipt.task_execution_id,
                assignment_id=receipt.assignment_id,
                expected_generation=receipt.attempted_generation,
            )
            state = self._store.read(identity)
            return bool(
                cleanup.generation == 0
                and cleanup.session_id is None
                and cleanup.runtime_absent
                and cleanup.outcome_known
                and state.launch_aborted is not None
                and state.launch_aborted.receipt == receipt
                and any(item.receipt == cleanup for item in state.cleanups)
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False

    def cleanup(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> ChildRuntimeCleanupReceipt:
        self._assert_binding()
        identity = self._identity(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            expected_generation=expected_generation,
        )
        with self._store.execution_guard(identity):
            state = self._store._read_fenced(identity)
            outcome_known = self._durable_outcome_is_known(state)
            if state.cleanups and state.cleanups[-1].receipt.runtime_absent:
                receipt = state.cleanups[-1].receipt
                usage_known = not (
                    receipt.measured_usage is not None
                    and receipt.measured_usage.unknown_dimensions()
                )
                if (
                    receipt.session_id != session_id
                    or receipt.outcome_known != outcome_known
                    or (
                        receipt.responsibility_receipt_ref is None
                    )
                    != (outcome_known and usage_known)
                ):
                    raise ChildRuntimeConflictError(
                        "Child cleanup axes or session changed"
                    )
                return receipt
            if state.lease is None or state.lease.lease.session_id != session_id:
                raise ChildRuntimeConflictError(
                    "Child cleanup lacks its exact runtime lease"
                )
            runtime_absent = False
            target_job_id = state.claimed.job_id if state.claimed is not None else ""
            target_step_id = (
                state.claimed.job_step_id if state.claimed is not None else ""
            )
            if state.turns:
                try:
                    current_request, _, _ = self._current_request(
                        identity=identity,
                        state=state,
                    )
                    target_job_id = current_request.job_id
                    target_step_id = current_request.step_id
                except ChildRuntimeError:
                    pass
            terminal_payload: Mapping[str, object] | None = None
            try:
                terminal_payload = self._runtime_call(
                    "poll",
                    target_job_id,
                    target_step_id,
                )
            except (KeyError, RuntimeError) as error:
                runtime_absent = _runtime_record_is_absent(error)
            except Exception:
                pass
            if (
                not runtime_absent
                and terminal_payload is not None
                and terminal_payload.get("state")
                not in {"succeeded", "failed", "cancelled"}
            ):
                try:
                    terminal_payload = self._runtime_call(
                        "cancel",
                        target_job_id,
                        target_step_id,
                    )
                    terminal_payload = self._wait_for_runtime_terminal(
                        job_id=target_job_id,
                        step_id=target_step_id,
                        initial=terminal_payload,
                    )
                except (KeyError, RuntimeError) as error:
                    runtime_absent = _runtime_record_is_absent(error)
                except Exception:
                    terminal_payload = None
            if (
                terminal_payload is not None
                and terminal_payload.get("state") in {"succeeded", "failed"}
                and state.terminal is None
            ):
                state = self._materialize_terminal_fenced(
                    identity=identity,
                    state=state,
                    payload=terminal_payload,
                )
                outcome_known = True
            transport_terminal = bool(
                runtime_absent
                or state.terminal is not None
                or (
                    terminal_payload is not None
                    and terminal_payload.get("state") == "cancelled"
                )
            )
            if transport_terminal:
                try:
                    if not runtime_absent:
                        self._consume_durable_session_terminals(
                            identity=identity,
                            state=state,
                        )
                    runtime_absent = self._release_runtime_session(
                        self._job_ids(identity)[0]
                    )
                except (KeyError, RuntimeError) as error:
                    runtime_absent = _runtime_record_is_absent(error)
                    if runtime_absent:
                        try:
                            runtime_absent = self._release_runtime_session(
                                self._job_ids(identity)[0]
                            )
                        except Exception:
                            runtime_absent = False
                except Exception:
                    runtime_absent = False
            responsibility: str | None = None
            attempt = len(state.cleanups) + 1
            now = self._time.read_current_time_unix_ms(identity.execution_id)
            method = state.claimed.measurement_method_ref if state.claimed is not None else None
            measured = (
                self._runtime_measurement(
                    state=state, measured_at_unix_ms=now,
                    artifacts=(state.terminal.result_artifact,) if state.terminal else (),
                )
                if method is not None else None
            )
            if not outcome_known or (measured is not None and measured.unknown_dimensions()):
                responsibility = (
                    f"child-cleanup-unknown-{identity.identity_sha256[:40]}-"
                    f"{len(state.cleanups) + 1}"
                )
            receipt = ChildRuntimeCleanupReceipt(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                generation=expected_generation,
                session_id=session_id,
                cleanup_receipt_ref=(
                    f"child-cleanup-{identity.identity_sha256[:40]}-{attempt}"
                ),
                runtime_absent=runtime_absent,
                outcome_known=outcome_known,
                responsibility_receipt_ref=responsibility,
                cleaned_at_unix_ms=now,
                measured_usage=measured,
                measurement_method_ref=method,
            )
            values = {
                "identity": identity,
                "receipt": receipt,
                "attempt": attempt,
            }
            fact = _create_fact(_ChildRuntimeCleanupFact, values)
            updated = self._store.append_fenced(
                identity,
                event_type=_CLEANED_EVENT,
                fact=fact,
                occurred_at_unix_ms=now,
                idempotency_suffix=f"cleaned-{attempt}",
            )
            return updated.cleanups[-1].receipt

    def verify_cleanup(
        self,
        receipt: ChildRuntimeCleanupReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> bool:
        try:
            identity = self._identity(
                task_execution_id=task_execution_id,
                assignment_id=assignment_id,
                expected_generation=expected_generation,
            )
            state = self._store.read(identity)
            return bool(
                receipt.session_id == session_id
                and any(item.receipt == receipt for item in state.cleanups)
            )
        except (ChildRuntimeError, StoreError, TypeError, ValueError):
            return False
