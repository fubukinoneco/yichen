from __future__ import annotations

import inspect
import json
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.tool_package_resolver import HostToolPackageGateway
from core.yichen_llm_workbench.v2.artifacts import (
    ArtifactEncoding,
    ArtifactIngressService,
    DeterministicEnvelopeProjector,
    OutputProjectionPolicy,
    OutputProjectorRegistry,
    ProjectionDraft,
)
from core.yichen_llm_workbench.v2.budget import SettlementDisposition
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ErrorEnvelope,
    TaskLifecycleState,
    TaskPhase,
    ToolAttemptState,
    ToolExecutionDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.identity_contracts import (
    AgentIdentity,
    AgentKind,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    EffectLeaseFence,
    EffectStartAuthorization,
    EffectStartReceipt,
    EffectStartSinkClaim,
    LifecycleController,
    ToolEffectStartRequest,
)
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
    UsageMeasurementBinding,
)
from core.yichen_llm_workbench.v2.progress import (
    ProgressFailureClass,
    ProgressObservation,
)
from core.yichen_llm_workbench.v2.store import (
    DEFAULT_MAX_TRANSACTION_BYTES,
    LedgerEvent,
    TaskExecutionStore,
)
from core.yichen_llm_workbench.v2.tool_artifacts import GenericPackageHostError
from core.yichen_llm_workbench.v2.tools.mcp_adapter import (
    ManagedMCPExecutionBackend,
    ManagedMCPHost,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import V2ToolPackageHost
from core.yichen_llm_workbench.v2.steps import (
    B05_TOOL_EFFECT_AUTHORITY_REF,
    STEP_CURSOR_EVENT,
    CursorKind,
    StepCursorEventData,
    StepExecutionCursor,
    ToolInvocationRequest,
)
from core.yichen_llm_workbench.v2.tools import (
    B03DurableToolAttemptLedger,
    B03TaskRoutedToolVerifierPorts,
    B04ToolEffectStartVerifier,
    B05ToolExecutionPortAdapter,
    GatewayAttemptPhase,
    InMemoryToolAttemptLedger,
    InMemoryToolBudgetAuthority,
    ManagedMCPDescriptorAdapter,
    ManagedMCPToolSpec,
    RuntimeToolMutationDenied,
    SkillDisclosureController,
    TaskToolEnvelopeRequest,
    ToolAuthorizationDecision,
    ToolAvailabilityState,
    ToolBackendOutcome,
    ToolCancellationSemantics,
    ToolEffectClass,
    ToolEffectStartBindingVerification,
    ToolEnvelopeViolation,
    ToolGatewayInvocation,
    ToolHealthSnapshot,
    ToolIdempotencySemantics,
    ToolOriginDescriptor,
    ToolPackageDescriptorAdapter,
    ToolPackageExecutionBackend,
    ToolPackageHostDormantError,
    ToolPackageManagementBinding,
    ToolPackageV2HostResult,
    ToolResultProjector,
    ToolSecurityDescriptor,
    ToolSourceKind,
    UnifiedToolDescriptor,
    UnifiedToolExecutionGateway,
    UnifiedToolRegistry,
    compose_b09_b06_verifier_ports,
    map_package_business_disposition,
    package_host_v2_protocol_gaps,
    tool_terminal_cursor_binding,
    canonical_tool_sha256,
)
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    ToolGatewayConflictError,
    ToolGatewayDormantError,
    ToolGatewayInjectedCrash,
    ToolUsageMeasurementVerifier,
    effect_receipt_ref,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_codec import (
    B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
    _read_b09_tool_attempt_authority,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    DetachedToolExecutionContextFactory,
    DetachedToolWallClockHighWater,
    TaskToolExecutionContextFactory,
    ToolExecutionControl,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import (
    NoExecutionEvidenceKind,
    ToolBackendRequest,
    ToolBudgetReservationRefused,
    ToolBudgetReservationRefusalBinding,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _origin,
    _request,
)
from tests.yichen_llm_workbench.test_tool_package import _manifest


NOW = 1_777_100_000_000
EXECUTION_ID = "task-b09-1"


def _identity() -> AgentIdentity:
    return AgentIdentity(
        agent_authority_namespace="person-01/workbench",
        agent_id="bootes@20260825T010203123456Z-000001",
        agent_kind=AgentKind.MAIN,
        english_name_key="bootes",
        durable_hlc_time="20260825T010203123456Z-000001",
    )


def _owner(execution_id: str = EXECUTION_ID) -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=_identity(),
    )


def _common_descriptor(
    *,
    descriptor_ref: str = "tool:common:echo-v1",
    display_name: str = "Echo",
) -> UnifiedToolDescriptor:
    origin = ToolOriginDescriptor.create(
        source_kind=ToolSourceKind.COMMON,
        origin_ref="common-tool:echo",
        origin_authority_ref="workbench:v2:common-tool-registry",
        execution_authority_ref="workbench:v2:native-tool-host",
        package_id=None,
        package_version=None,
        package_digest=None,
        package_handler_ref=None,
        package_host_operation=None,
        mcp_server_ref=None,
        mcp_configuration_sha256=None,
        skill_ref=None,
        delegated_descriptor_ref=None,
        managed_asset_refs=(),
    )
    security = ToolSecurityDescriptor.create(
        authorization_policy_ref="policy:tool:default",
        permission_authority_ref="authority:permissions",
        permission_refs=(),
        sandbox_policy_ref="sandbox:default",
        network_policy_ref="network:deny",
        credential_authority_ref=None,
        secret_material_visible_to_model=False,
    )
    health = ToolHealthSnapshot.create(
        state=ToolAvailabilityState.AVAILABLE,
        health_revision=1,
        checked_at_unix_ms=NOW,
        reason_code=None,
    )
    return UnifiedToolDescriptor.create(
        descriptor_ref=descriptor_ref,
        descriptor_version=1,
        display_name=display_name,
        description="A managed common tool used by the B09 contract tests.",
        origin=origin,
        input_schema={
            "type": "object",
            "properties": {"message": {"type": "string"}},
            "required": ["message"],
            "additionalProperties": False,
        },
        output_schema={},
        security=security,
        effect_class=ToolEffectClass.WORKBENCH_STATE,
        idempotency_semantics=ToolIdempotencySemantics.QUERY_BEFORE_RETRY,
        concurrency_class_ref="common:echo",
        cost_class_ref="common:echo",
        rate_scope_ref="common:local",
        retry_policy_ref="workbench:v2:query-before-retry",
        timeout_ms=5_000,
        cancellation_semantics=ToolCancellationSemantics.COOPERATIVE,
        output_projector_ref="workbench:v2:deterministic-envelope",
        output_projector_revision=1,
        required_capability_refs=(),
        provided_capability_refs=("common.echo",),
        progressive_disclosure_tags=("common",),
        health=health,
    )


def _package_binding(*, available: bool = True) -> ToolPackageManagementBinding:
    return ToolPackageManagementBinding(
        host_authority_ref="host:resource-index",
        permission_authority_ref="authority:resource-index",
        permission_refs=(),
        authorization_policy_ref="policy:resource-index",
        sandbox_policy_ref="sandbox:module-host",
        network_policy_ref="network:module-host",
        credential_authority_ref=None,
        managed_asset_refs=("asset:resource-index-manifest",),
        v2_attempt_protocol_available=available,
        checked_at_unix_ms=NOW,
    )


def _mcp_spec() -> ManagedMCPToolSpec:
    return ManagedMCPToolSpec.create(
        server_ref="mcp:managed-search",
        server_configuration_sha256="7" * 64,
        managed_tool_ref="search.query-v2",
        display_name="Echo",
        description="A preconfigured MCP search operation.",
        input_schema={"type": "object"},
        output_schema={},
        execution_authority_ref="host:mcp-manager",
        permission_authority_ref="authority:mcp",
        permission_refs=(),
        authorization_policy_ref="policy:mcp:search",
        sandbox_policy_ref="sandbox:mcp",
        network_policy_ref="network:mcp-managed",
        credential_authority_ref="credentials:mcp-manager",
        managed_asset_refs=("asset:mcp-config",),
        required_capability_refs=(),
        timeout_ms=10_000,
        healthy=True,
        checked_at_unix_ms=NOW,
    )


def _registry_context(
    descriptor: UnifiedToolDescriptor,
    *,
    execution_id: str = EXECUTION_ID,
):
    registry = UnifiedToolRegistry(clock=lambda: NOW)
    registry.register_management_descriptor(descriptor)
    snapshot = registry.seal_management_registry()
    envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=execution_id,
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=(descriptor.descriptor_ref,),
            allowed_capability_refs=descriptor.required_capability_refs,
            allowed_permission_refs=descriptor.security.permission_refs,
            policy_ref="policy:task-tools",
            frozen_at_unix_ms=NOW,
        )
    )
    disclosure = registry.disclose_step_tools(
        envelope=envelope,
        step_id="step-1",
        descriptor_refs=(descriptor.descriptor_ref,),
        policy_receipt_ref="policy-receipt-1",
        disclosed_at_unix_ms=NOW,
    )
    return registry, envelope, disclosure


def _effect_receipt(
    *,
    attempt_ref: str,
    authorization_sha256: str,
    execution_id: str = EXECUTION_ID,
) -> EffectStartReceipt:
    request_sha256 = canonical_sha256(
        {"attempt_ref": attempt_ref, "kind": "tool"}
    )
    claim_payload = {"attempt_ref": attempt_ref, "claimed": True}
    claim = EffectStartSinkClaim(
        authority_ref="b05.main-agent.tool-effect",
        kind="tool",
        task_execution_id=execution_id,
        idempotency_key=attempt_ref,
        authorization_payload_sha256=authorization_sha256,
        authorized_head_transaction_sha256="4" * 64,
        authorized_sequence=2,
        authorized_generation=1,
        trusted_now_unix_ms=NOW,
        authorization_deadline_unix_ms=NOW + 10_000,
        request_sha256=request_sha256,
        sink_claim_ref="claim-tool-1",
        sink_claim_receipt=claim_payload,
        sink_claim_sha256=canonical_sha256(claim_payload),
        started_at_unix_ms=NOW,
    )
    return EffectStartReceipt(
        command_id="command-tool-start-1",
        authority_ref=claim.authority_ref,
        kind="tool",
        task_execution_id=execution_id,
        idempotency_key=attempt_ref,
        authorization_payload_sha256=authorization_sha256,
        authorized_head_transaction_sha256="4" * 64,
        authorized_sequence=2,
        authorized_generation=1,
        trusted_now_unix_ms=NOW,
        authorization_deadline_unix_ms=NOW + 10_000,
        request_sha256=request_sha256,
        sink_claim=claim,
        committed_sequence=3,
        resulting_generation=1,
        committed_lifecycle_state=TaskLifecycleState.ACTIVE,
        status="started",
        committed_head_transaction_sha256="5" * 64,
    )


def _invocation(
    descriptor: UnifiedToolDescriptor,
    envelope,
    disclosure,
    *,
    attempt_ref: str,
    arguments: dict[str, object] | None = None,
    execution_id: str = EXECUTION_ID,
    owner: AgentExecutionOwner | None = None,
) -> tuple[object, EffectStartReceipt, ToolAuthorizationDecision]:
    from core.yichen_llm_workbench.v2.tools import ToolGatewayInvocation

    authorization_sha256 = "6" * 64
    receipt = _effect_receipt(
        attempt_ref=attempt_ref,
        authorization_sha256=authorization_sha256,
        execution_id=execution_id,
    )
    invocation = ToolGatewayInvocation.create(
        execution_id=execution_id,
        owner=owner or _owner(execution_id),
        generation=1,
        step_id="step-1",
        plan_item_id="plan-item-1",
        plan_revision_id="plan-revision-1",
        attempt_ref=attempt_ref,
        call_ref=f"call-{attempt_ref}",
        descriptor_ref=descriptor.descriptor_ref,
        task_envelope_sha256=envelope.envelope_sha256,
        step_disclosure_sha256=disclosure.disclosure_sha256,
        arguments=arguments or {"message": "hello"},
        idempotency_key=attempt_ref,
        effect_intent_ref=f"intent-{attempt_ref}",
        effect_intent_sha256="8" * 64,
        effect_authorization_payload_sha256=authorization_sha256,
        requested_at_unix_ms=NOW,
    )
    decision = ToolAuthorizationDecision.create(
        attempt_ref=attempt_ref,
        descriptor_ref=descriptor.descriptor_ref,
        allowed=True,
        policy_ref=envelope.policy_ref,
        reason_code="policy.allowed",
        decision_receipt_ref=f"decision-{attempt_ref}",
    )
    return invocation, receipt, decision


def _provenance(
    *,
    attempt_ref: str,
    receipt_ref: str,
    source_kind: MeasurementSourceKind = MeasurementSourceKind.TOOL_RECEIPT,
    authority_ref: str = "workbench:v2:native-tool-host",
) -> MeasurementProvenance:
    values = {
        "schema_version": "1.0",
        "authority_ref": authority_ref,
        "source_kind": source_kind,
        "source_receipt_ref": receipt_ref,
        "source_receipt_sha256": canonical_sha256(
            {"receipt_ref": receipt_ref}
        ),
        "attempt_ref": attempt_ref,
        "generation": 1,
        "method_ref": "host-cumulative-receipt-v1",
        "measured_at_unix_ms": NOW + 20,
        "cumulative": True,
    }
    return MeasurementProvenance(
        **values,
        provenance_sha256=canonical_sha256(values),
    )


def _rebind_usage(
    binding: UsageMeasurementBinding,
    **updates,
) -> UsageMeasurementBinding:
    values = {
        "schema_version": binding.schema_version,
        "authority_ref": binding.authority_ref,
        "execution_id": binding.execution_id,
        "generation": binding.generation,
        "reservation_id": binding.reservation_id,
        "reservation_sha256": binding.reservation_sha256,
        "dispatch_ref": binding.dispatch_ref,
        "dispatch_sha256": binding.dispatch_sha256,
        "effect_receipt_ref": binding.effect_receipt_ref,
        "effect_receipt_sha256": binding.effect_receipt_sha256,
        "attempt_ref": binding.attempt_ref,
        "result_ref": binding.result_ref,
        "result_sha256": binding.result_sha256,
        "cumulative_usage": binding.cumulative_usage,
        "provenance": binding.provenance,
        "no_execution_evidence_ref": binding.no_execution_evidence_ref,
        "no_execution_evidence_sha256": binding.no_execution_evidence_sha256,
        "responsibility_receipt_ref": binding.responsibility_receipt_ref,
    }
    values.update(updates)
    return UsageMeasurementBinding(
        **values,
        binding_sha256=canonical_tool_sha256(values),
    )


def _outcome(
    *,
    attempt_ref: str,
    state: ToolAttemptState = ToolAttemptState.SUCCEEDED,
    payload: str = "ok",
    cumulative_usage: MeasuredBudgetVector | None = None,
    source_kind: MeasurementSourceKind = MeasurementSourceKind.TOOL_RECEIPT,
    authority_ref: str = "workbench:v2:native-tool-host",
) -> ToolBackendOutcome:
    receipt_ref = f"host-receipt-{attempt_ref}"
    if state is ToolAttemptState.OUTCOME_UNKNOWN:
        return ToolBackendOutcome.create(
            attempt_ref=attempt_ref,
            result_ref=f"result-{attempt_ref}-unknown",
            state=state,
            disposition=ToolExecutionDisposition.OUTCOME_UNKNOWN,
            executed=None,
            effect=None,
            effect_ref=None,
            outcome_known=False,
            retryable=True,
            retry_after_unix_ms=NOW + 1_000,
            receipt_ref=receipt_ref,
            responsibility_receipt_ref=receipt_ref,
            measurement_responsibility_receipt_ref=receipt_ref,
            payload={"status": "outcome_unknown"},
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.unknown_all(),
            measurement_provenance=(
                _provenance(
                    attempt_ref=attempt_ref,
                    receipt_ref=receipt_ref,
                    source_kind=source_kind,
                    authority_ref=authority_ref,
                ),
            ),
            error=ErrorEnvelope(
                code="llm.tool_outcome_unknown",
                message="the host outcome is not yet known",
                retryable=True,
                details={},
                cause_ref=None,
            ),
            completed_at_unix_ms=NOW + 20,
        )
    error = (
        ErrorEnvelope(
            code="llm.tool_failed",
            message="the managed tool failed",
            retryable=False,
            details={},
            cause_ref=None,
        )
        if state is ToolAttemptState.FAILED
        else None
    )
    usage = (
        cumulative_usage
        if cumulative_usage is not None
        else MeasuredBudgetVector.known_zero(
            tool_cost_units=1,
            artifact_bytes=len(payload.encode()),
        )
    )
    return ToolBackendOutcome.create(
        attempt_ref=attempt_ref,
        result_ref=f"result-{attempt_ref}-{state.value}",
        state=state,
        disposition=ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        retryable=False,
        retry_after_unix_ms=None,
        receipt_ref=receipt_ref,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=(
            receipt_ref if usage.unknown_dimensions() else None
        ),
        payload=payload,
        media_type="text/plain",
        encoding=ArtifactEncoding.UTF8,
        cumulative_usage=usage,
        measurement_provenance=(
            _provenance(
                attempt_ref=attempt_ref,
                receipt_ref=receipt_ref,
                source_kind=source_kind,
                authority_ref=authority_ref,
            ),
        ),
        error=error,
        completed_at_unix_ms=NOW + 20,
    )


class _Backend:
    def __init__(
        self,
        descriptor_ref: str,
        outcome: ToolBackendOutcome,
        *,
        reconciled: ToolBackendOutcome | None = None,
    ) -> None:
        self.descriptor_ref = descriptor_ref
        self.outcome = outcome
        self.reconciled = reconciled
        self.persisted: ToolBackendOutcome | None = None
        self.execute_count = 0
        self.query_count = 0
        self.reconcile_count = 0
        self.query_context = None
        self.execute_context = None

    def query(self, request, *, context):
        context.assert_request(request)
        assert request.descriptor_ref == self.descriptor_ref
        self.query_context = context
        self.query_count += 1
        return self.persisted

    def execute(self, request, *, context):
        context.assert_request(request)
        assert request.attempt_ref == self.outcome.attempt_ref
        self.execute_context = context
        self.execute_count += 1
        self.persisted = self.outcome
        return self.outcome

    def reconcile(self, request, *, context):
        context.assert_request(request)
        assert request.attempt_ref == self.outcome.attempt_ref
        self.reconcile_count += 1
        if self.reconciled is not None:
            self.persisted = self.reconciled
            return self.reconciled
        return self.persisted


class _FailingBackend(_Backend):
    def __init__(
        self,
        *args,
        query_error: Exception | None = None,
        execute_error: Exception | None = None,
        reconcile_error: Exception | None = None,
        **kwargs,
    ) -> None:
        super().__init__(*args, **kwargs)
        self.query_error = query_error
        self.execute_error = execute_error
        self.reconcile_error = reconcile_error

    def query(self, request, *, context):
        result = super().query(request, context=context)
        if self.query_error is not None:
            raise self.query_error
        return result

    def execute(self, request, *, context):
        if self.execute_error is not None:
            context.assert_request(request)
            self.execute_count += 1
            raise self.execute_error
        return super().execute(request, context=context)

    def reconcile(self, request, *, context):
        if self.reconcile_error is not None:
            context.assert_request(request)
            self.reconcile_count += 1
            raise self.reconcile_error
        return super().reconcile(request, context=context)


class _ProjectionReached(RuntimeError):
    pass


class _ProjectionProbe:
    def __init__(self) -> None:
        self.calls = 0

    def project(self, **_kwargs):
        self.calls += 1
        raise _ProjectionReached


class _EffectVerifier:
    def __init__(self, *, reject: bool = False) -> None:
        self.reject = reject
        self.calls = 0

    def verify_tool_effect_start(
        self,
        *,
        invocation,
        effect_receipt,
        authorization,
    ):
        self.calls += 1
        if self.reject:
            return None
        values = {
            "schema_version": "1.0",
            "verifier_ref": "test:protected-b04-tool-effect",
            "execution_id": invocation.execution_id,
            "generation": invocation.generation,
            "step_id": invocation.step_id,
            "attempt_ref": invocation.attempt_ref,
            "descriptor_ref": invocation.descriptor_ref,
            "task_envelope_sha256": invocation.task_envelope_sha256,
            "step_disclosure_sha256": invocation.step_disclosure_sha256,
            "arguments_sha256": canonical_tool_sha256(invocation.arguments),
            "tool_request_sha256": canonical_sha256(
                {
                    "step_id": invocation.step_id,
                    "tool_ref": invocation.descriptor_ref,
                    "arguments": invocation.model_dump(mode="json")["arguments"],
                }
            ),
            "effect_intent_ref": invocation.effect_intent_ref,
            "effect_intent_sha256": invocation.effect_intent_sha256,
            "authorization_decision_sha256": authorization.decision_sha256,
            "authorization_payload_sha256": (
                effect_receipt.authorization_payload_sha256
            ),
            "b04_effect_request_sha256": effect_receipt.request_sha256,
            "b04_effect_receipt_ref": effect_receipt_ref(effect_receipt),
            "b04_effect_receipt_sha256": canonical_sha256(effect_receipt),
            "idempotency_key": invocation.idempotency_key,
        }
        return ToolEffectStartBindingVerification(
            **values,
            verification_sha256=canonical_tool_sha256(values),
        )


@pytest.mark.parametrize(
    ("source", "provenance_kind", "reaches_projection"),
    (
        ("common", MeasurementSourceKind.TOOL_RECEIPT, True),
        ("common", MeasurementSourceKind.MCP_RECEIPT, False),
        ("common", MeasurementSourceKind.LOCAL_NO_EXECUTION, False),
        ("common", MeasurementSourceKind.TOOL_PROJECTION, False),
        ("package", MeasurementSourceKind.PACKAGE_HOST_RECEIPT, True),
        ("package", MeasurementSourceKind.TOOL_RECEIPT, False),
        ("mcp", MeasurementSourceKind.MCP_RECEIPT, True),
        ("mcp", MeasurementSourceKind.PACKAGE_HOST_RECEIPT, False),
    ),
)
def test_gateway_checks_descriptor_provenance_before_artifact_projection(
    source: str,
    provenance_kind: MeasurementSourceKind,
    reaches_projection: bool,
) -> None:
    if source == "common":
        descriptor = _common_descriptor()
    elif source == "package":
        descriptor = ToolPackageDescriptorAdapter().adapt(
            _manifest(),
            _package_binding(),
        )[0]
    else:
        descriptor = ManagedMCPDescriptorAdapter().adapt(_mcp_spec())
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = f"tool-attempt-provenance-{source}-{provenance_kind.value}"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
        arguments=(
            {"base_revision": 1, "action": {"kind": "echo"}}
            if source == "package"
            else None
        ),
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(
            attempt_ref=attempt_ref,
            source_kind=provenance_kind,
            authority_ref=descriptor.origin.execution_authority_ref,
        ),
    )
    projector = _ProjectionProbe()
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=projector,
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    expected_error = _ProjectionReached if reaches_projection else ToolGatewayConflictError
    with pytest.raises(expected_error):
        gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
    assert projector.calls == int(reaches_projection)


class _ProtectedEffectReader:
    def __init__(self, lifecycle, domain) -> None:
        self.lifecycle = lifecycle
        self.domain = domain

    def read_lifecycle_view(self, execution_id: str):
        assert execution_id == EXECUTION_ID
        return self.lifecycle

    def read_domain_events(self, execution_id: str, *, event_types=None):
        assert execution_id == EXECUTION_ID
        assert event_types == (STEP_CURSOR_EVENT,)
        return self.domain


class _LifecycleStoreBinding:
    def __init__(self, store: TaskExecutionStore) -> None:
        self.task_store = store

    def read_lifecycle_view(self, execution_id: str):
        raise AssertionError(
            f"router construction must not re-read lifecycle state: {execution_id}"
        )


def _artifact_service_for_store(store: TaskExecutionStore) -> ArtifactIngressService:
    registry = OutputProjectorRegistry()
    registry.register(
        projector_ref="workbench:v2:deterministic-envelope",
        projector_revision=1,
        projector=DeterministicEnvelopeProjector(),
        policy=OutputProjectionPolicy.create(
            policy_ref="projection-policy:b09",
            policy_revision=1,
            model_max_bytes=2_048,
            secondary_model_max_bytes=1_024,
            ledger_max_bytes=2_048,
            ui_max_bytes=2_048,
            text_head_characters=512,
            text_tail_characters=256,
        ),
    )
    registry.seal()
    return ArtifactIngressService(
        artifact_store=store,
        projector_registry=registry,
    )


def _initialize_execution(
    store: TaskExecutionStore,
    execution_id: str,
) -> None:
    event = LedgerEvent.create(
        event_id=f"event-b09-init-{execution_id}",
        event_type="test.execution_initialized",
        payload={"execution_id": execution_id},
        task_execution_id=execution_id,
        occurred_at_unix_ms=1,
    )
    store.commit(
        execution_id,
        (event,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key=f"initialize-b09-{execution_id}",
        new_generation=1,
        committed_at_unix_ms=1,
    )


def _artifact_service(tmp_path: Path) -> tuple[ArtifactIngressService, TaskExecutionStore]:
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, EXECUTION_ID)
    return _artifact_service_for_store(store), store


class _RefusingBudgetAuthority(InMemoryToolBudgetAuthority):
    def __init__(self, *, envelope_sha256: str, registry_sha256: str) -> None:
        super().__init__()
        self._envelope_sha256 = envelope_sha256
        self._registry_sha256 = registry_sha256
        self.reserve_count = 0
        self.dispatch_count = 0
        self.settle_count = 0

    def reserve(self, *, invocation, descriptor, effect_receipt):
        del effect_receipt
        self.reserve_count += 1
        refusal = ToolBudgetReservationRefusalBinding.create(
            attempt_ref=invocation.attempt_ref,
            refusal_ref=f"b06-attempt-refusal:{invocation.attempt_ref}",
            reason_code="insufficient_soft_capacity",
            retryable=True,
            reservation_request_sha256=canonical_sha256(
                {
                    "attempt_ref": invocation.attempt_ref,
                    "descriptor_sha256": descriptor.descriptor_sha256,
                }
            ),
            task_envelope_sha256=self._envelope_sha256,
            descriptor_sha256=descriptor.descriptor_sha256,
            budget_policy_sha256="a" * 64,
            management_registry_sha256=self._registry_sha256,
            profile_ref="tool-attempt-profile:test-echo-v1",
            attempt_profile_sha256="b" * 64,
            b06_failure_sha256="d" * 64,
        )
        return ToolBudgetReservationRefused(refusal=refusal)

    def record_dispatch(self, **kwargs):
        self.dispatch_count += 1
        return super().record_dispatch(**kwargs)

    def settle(self, **kwargs):
        self.settle_count += 1
        return super().settle(**kwargs)


def test_registry_freezes_common_package_and_mcp_without_name_identity() -> None:
    common = _common_descriptor(display_name="Same title")
    package = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(),
    )[0]
    mcp = ManagedMCPDescriptorAdapter().adapt(_mcp_spec())
    renamed = _common_descriptor(
        descriptor_ref="tool:common:other-v1",
        display_name=common.display_name,
    )
    registry = UnifiedToolRegistry(clock=lambda: NOW)
    for descriptor in (common, package, mcp, renamed):
        registry.register_management_descriptor(descriptor)
    snapshot = registry.seal_management_registry()
    allowed = tuple(
        sorted((common.descriptor_ref, package.descriptor_ref, mcp.descriptor_ref))
    )
    envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id=EXECUTION_ID,
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=allowed,
            allowed_capability_refs=("resource_classification",),
            allowed_permission_refs=(),
            policy_ref="policy:task-tools",
            frozen_at_unix_ms=NOW,
        )
    )

    assert {item.origin.source_kind for item in envelope.descriptors} == {
        ToolSourceKind.COMMON,
        ToolSourceKind.MCP,
        ToolSourceKind.TOOL_PACKAGE,
    }
    assert common.display_name == renamed.display_name
    assert common.invocation_key != renamed.invocation_key
    assert package.origin.package_digest == _manifest().package_digest
    assert package.origin.execution_authority_ref == "host:resource-index"
    skill = SkillDisclosureController(registry=registry)
    skill_policy = skill.compile_policy(
        envelope=envelope,
        skill_ref="skill:resource-curation",
        skill_digest="9" * 64,
        requested_descriptor_refs=tuple(
            sorted((common.descriptor_ref, package.descriptor_ref))
        ),
    )
    skill_disclosure = skill.disclose(
        envelope=envelope,
        policy=skill_policy,
        step_id="step-skill",
        policy_receipt_ref="receipt-skill-disclosure",
    )
    assert set(skill_disclosure.descriptor_refs) == {
        common.descriptor_ref,
        package.descriptor_ref,
    }
    with pytest.raises(ToolEnvelopeViolation):
        skill.compile_policy(
            envelope=envelope,
            skill_ref="skill:overreach",
            skill_digest="8" * 64,
            requested_descriptor_refs=(renamed.descriptor_ref,),
        )
    with pytest.raises(ToolEnvelopeViolation):
        registry.disclose_step_tools(
            envelope=envelope,
            step_id="step-1",
            descriptor_refs=(renamed.descriptor_ref,),
            policy_receipt_ref="receipt-overreach",
        )
    with pytest.raises(RuntimeToolMutationDenied):
        registry.reject_runtime_install("new skill")
    with pytest.raises(RuntimeToolMutationDenied):
        registry.reject_runtime_connect("new MCP server")
    with pytest.raises(RuntimeToolMutationDenied):
        skill.reject_runtime_create("dynamic Skill")


def test_authorization_first_crash_replay_executes_once_and_keeps_large_success(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-crash-1"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    payload = "begin\n" + "x" * (220 * 1_024) + "\nend"
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref, payload=payload),
    )
    artifact_service, store = _artifact_service(tmp_path)
    ledger = InMemoryToolAttemptLedger()
    budget = InMemoryToolBudgetAuthority()
    crashed = {"done": False}

    def fault(stage: str) -> None:
        if stage == "after_backend_execute" and not crashed["done"]:
            crashed["done"] = True
            raise RuntimeError("simulated process loss")

    first = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        fault_injector=fault,
        allow_volatile_test_ledger=True,
    )
    with pytest.raises(RuntimeError, match="process loss"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    recovered = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 40,
        allow_volatile_test_ledger=True,
    )
    pair = recovered.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    assert backend.execute_count == 1
    assert pair.projected_result.result.attempt_state is ToolAttemptState.SUCCEEDED
    assert (
        pair.projected_result.result.measured_usage
        == pair.projected_result.lossless_measurement
    )
    with pytest.raises(
        ValidationError,
        match="legacy measured_cost conflicts with lossless measured_usage",
    ):
        pair.projected_result.result.model_copy(
            update={"measured_usage": MeasuredBudgetVector.unknown_all()}
        )
    assert pair.settlement.terminal_state == "settled"
    artifact = pair.projected_result.artifact_bundle.descriptor.artifact
    assert artifact.size_bytes > 200 * 1_024
    assert store.read_artifact(EXECUTION_ID, artifact).decode() == payload
    model_projection = pair.projected_result.artifact_bundle.model
    assert model_projection.secondary_projection is False
    assert model_projection.payload["content_summary"] == {
        "kind": "text",
        "content": payload,
        "content_inlined": True,
    }
    assert recovered.read_attempt(attempt_ref).phase is GatewayAttemptPhase.TERMINAL


def test_budget_refusal_is_durable_non_execution_and_recovers_same_tagged_pair(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-budget-refused"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, store = _artifact_service(tmp_path)
    budget = _RefusingBudgetAuthority(
        envelope_sha256=envelope.envelope_sha256,
        registry_sha256=envelope.management_registry_sha256,
    )
    crashed = False

    def fault(stage: str) -> None:
        nonlocal crashed
        if stage == "after_reservation_refusal_durable" and not crashed:
            crashed = True
            raise RuntimeError("crash:after_reservation_refusal_durable")

    first = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        fault_injector=fault,
    )
    with pytest.raises(
        RuntimeError,
        match="after_reservation_refusal_durable",
    ):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    refused_record = first.read_attempt(attempt_ref)
    assert refused_record is not None
    assert refused_record.phase is GatewayAttemptPhase.RESERVATION_REFUSED
    assert refused_record.reservation is None
    assert refused_record.reservation_refusal is not None

    reopened_store = TaskExecutionStore(tmp_path)
    reopened_ledger = B03DurableToolAttemptLedger(
        store=reopened_store,
        execution_id=EXECUTION_ID,
    )
    recovered = UnifiedToolExecutionGateway(
        ledger=reopened_ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(
            _artifact_service_for_store(reopened_store)
        ),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 40,
    )
    pair = recovered.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    assert pair.accounting.kind == "reservation_refused"
    assert pair.reservation_refusal == refused_record.reservation_refusal
    assert pair.measurement_binding is None
    assert pair.settlement is None
    assert pair.no_execution_evidence is not None
    assert (
        pair.no_execution_evidence.evidence_kind
        is NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
    )
    assert pair.projected_result.result.attempt_state is ToolAttemptState.REJECTED
    assert pair.projected_result.result.executed is False
    assert pair.projected_result.result.effect is False
    assert backend.query_count == backend.execute_count == 0
    assert budget.dispatch_count == budget.settle_count == 0

    cursor_binding = tool_terminal_cursor_binding(pair)
    assert cursor_binding.accounting.kind == "reservation_refused"
    assert cursor_binding.reservation_refusal is not None
    assert cursor_binding.settlement is None
    tool_request = ToolInvocationRequest(
        step_id=invocation.step_id,
        tool_ref=invocation.descriptor_ref,
        arguments=invocation.model_dump(mode="json")["arguments"],
    )
    step_result = B05ToolExecutionPortAdapter._step_result(
        pair=pair,
        request_sha256=canonical_sha256(tool_request),
    )
    assert step_result.state == "completed"
    completed_cursor = StepExecutionCursor(
        step_id=invocation.step_id,
        cursor_revision=2,
        kind=CursorKind.TOOL_COMPLETED,
        attempt_id=attempt_ref,
        request_sha256=canonical_sha256(tool_request),
        frozen_step_sha256="c" * 64,
        receipt_ref=pair.b04_effect_receipt_ref,
        result_sha256=pair.pair_sha256,
        effect_start_receipt_sha256=pair.b04_effect_receipt_sha256,
        effect_start_sink_claim_ref=receipt.sink_claim.sink_claim_ref,
        outcome_known=True,
        tool_terminal_binding=step_result.terminal_binding,
    )
    assert completed_cursor.kind is CursorKind.TOOL_COMPLETED

    terminal = reopened_ledger.read(attempt_ref)
    assert terminal is not None
    assert terminal.phase is GatewayAttemptPhase.TERMINAL
    assert terminal.call_result_pair == pair
    terminal_event = next(
        event
        for transaction in reversed(
            reopened_store.read_transactions(EXECUTION_ID)
        )
        for event in transaction.events
        if event.event_type == "b09.tool_attempt.snapshot"
        and event.payload["record"]["phase"] == "terminal"
    )
    assert terminal_event.payload["schema_version"] == "3.0"

    second_reopen = B03DurableToolAttemptLedger(
        store=TaskExecutionStore(tmp_path),
        execution_id=EXECUTION_ID,
    ).read(attempt_ref)
    assert second_reopen == terminal


def test_b03_large_backend_payload_is_artifact_bound_and_terminal_replays(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-large-durable-result"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    payload = "begin\n" + "x" * (DEFAULT_MAX_TRANSACTION_BYTES + 256 * 1_024) + "\nend"
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref, payload=payload),
    )
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, EXECUTION_ID)

    class WorstCaseLegalProjector:
        def project(self, **_kwargs):
            return ProjectionDraft(
                model={"kind": "max_model", "content": "m" * (900 * 1_024)},
                ledger={"kind": "max_ledger", "content": "l" * (900 * 1_024)},
                ui_diagnostic={"kind": "max_ui", "content": "u" * (900 * 1_024)},
            )

    registry = OutputProjectorRegistry()
    registry.register(
        projector_ref="workbench:v2:deterministic-envelope",
        projector_revision=1,
        projector=WorstCaseLegalProjector(),
        policy=OutputProjectionPolicy.create(
            policy_ref="projection-policy:b09-max-legal",
            policy_revision=1,
            model_max_bytes=1_024 * 1_024,
            secondary_model_max_bytes=1_024 * 1_024,
            ledger_max_bytes=1_024 * 1_024,
            ui_max_bytes=1_024 * 1_024,
            text_head_characters=32_768,
            text_tail_characters=32_768,
        ),
    )
    registry.seal()
    artifact_service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=registry,
    )
    budget = InMemoryToolBudgetAuthority()
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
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
    transactions = store.read_transactions(EXECUTION_ID)
    terminal_transaction = next(
        transaction
        for transaction in reversed(transactions)
        if any(
            event.event_type == "b09.tool_attempt.snapshot"
            and event.payload["record"]["phase"] == "terminal"
            for event in transaction.events
        )
    )
    terminal_event = next(
        event
        for event in terminal_transaction.events
        if event.event_type == "b09.tool_attempt.snapshot"
    )
    compact = terminal_event.payload["record"]
    assert terminal_event.payload["schema_version"] == "3.0"
    assert "invocation" not in compact
    assert "frozen_envelope" not in compact
    assert "frozen_disclosure" not in compact
    assert terminal_event.payload["authority_artifact"] in [
        item.model_dump(mode="json")
        for item in terminal_event.artifact_refs
    ]
    assert "payload" not in compact["backend_outcome"]
    assert compact["projected_result"]["result"]["model_projection"] == {}
    assert compact["projected_result"]["result"]["ledger_projection"] == {}
    assert "payload" not in compact["projected_result"]["artifact_bundle"]["model"]
    assert "payload" not in compact["projected_result"]["artifact_bundle"]["ledger"]
    assert "payload" not in compact["projected_result"]["artifact_bundle"]["ui_diagnostic"]
    assert "projected_result" not in compact["call_result_pair"]
    assert compact["call_result_pair"]["embedded_projected_result"] is None
    terminal_size_bytes = len(terminal_transaction.encoded())
    assert terminal_size_bytes < DEFAULT_MAX_TRANSACTION_BYTES

    canonical_artifact = pair.projected_result.artifact_bundle.descriptor.artifact
    assert canonical_artifact.size_bytes > DEFAULT_MAX_TRANSACTION_BYTES
    assert store.read_artifact(EXECUTION_ID, canonical_artifact).decode() == payload
    assert all(
        projection.projection_size_bytes > 800 * 1_024
        for projection in (
            pair.projected_result.artifact_bundle.model,
            pair.projected_result.artifact_bundle.ledger,
            pair.projected_result.artifact_bundle.ui_diagnostic,
        )
    )

    query_count = backend.query_count
    execute_count = backend.execute_count
    reopened_store = TaskExecutionStore(tmp_path)
    reopened_ledger = B03DurableToolAttemptLedger(
        store=reopened_store,
        execution_id=EXECUTION_ID,
    )
    reopened_record = reopened_ledger.read(attempt_ref)
    assert reopened_record is not None
    assert reopened_record.phase is GatewayAttemptPhase.TERMINAL
    assert reopened_record.backend_outcome is not None
    assert reopened_record.backend_outcome.payload == payload
    recovered = UnifiedToolExecutionGateway(
        ledger=reopened_ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(
            _artifact_service_for_store(reopened_store)
        ),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 40,
    )
    replayed = recovered.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    assert replayed == pair
    assert backend.query_count == query_count
    assert backend.execute_count == execute_count == 1


def test_b03_v3_attempt_authority_is_stored_once_and_reused_by_snapshots(
    tmp_path: Path,
    monkeypatch,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-v3-authority-once"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, store = _artifact_service(tmp_path)
    from tests.yichen_llm_workbench.v2.legacy_context_cache_fixture import MemoryCache

    live_cache = MemoryCache()
    monkeypatch.setattr(store, "_cached_live_value", live_cache._cached_live_value)
    authority_writes: list[bytes] = []
    original_put_artifact = store.put_artifact
    from core.yichen_llm_workbench.v2.steps import TASK_TOOL_CATALOG_MEDIA_TYPE
    from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
    from core.yichen_llm_workbench.v2.tools.registry import (
        _AcceptedTaskToolCatalog, _AcceptedTaskToolCatalogCell, task_tool_catalog_cache_key,
    )
    catalog_artifact = original_put_artifact(
        EXECUTION_ID, canonical_json_bytes(envelope), media_type=TASK_TOOL_CATALOG_MEDIA_TYPE,
    )
    catalog_cell = live_cache._cached_live_value(
        EXECUTION_ID, "tool-authority.task-envelope.v2", "current", _AcceptedTaskToolCatalogCell,
    )
    catalog_cell.resolve(key=task_tool_catalog_cache_key(envelope), artifact=catalog_artifact,
                         builder=lambda: _AcceptedTaskToolCatalog(envelope, catalog_artifact))

    def observe_authority_write(
        execution_id: str,
        content: bytes,
        *,
        media_type: str,
    ):
        assert media_type != TASK_TOOL_CATALOG_MEDIA_TYPE, "Attempt rewrote its existing Task catalog"
        if media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            authority_writes.append(content)
        return original_put_artifact(
            execution_id,
            content,
            media_type=media_type,
        )

    monkeypatch.setattr(store, "put_artifact", observe_authority_write)
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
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

    snapshots = [
        event
        for transaction in store.read_transactions(EXECUTION_ID)
        for event in transaction.events
        if event.event_type == "b09.tool_attempt.snapshot"
        and event.payload["attempt_ref"] == attempt_ref
    ]
    assert len(snapshots) > 1
    assert len(authority_writes) == 1
    wire_authority = json.loads(authority_writes[0])
    assert wire_authority["schema_version"] == "2.0"
    assert "frozen_envelope" not in wire_authority and "frozen_disclosure" not in wire_authority
    assert wire_authority["tool_authority"]["task_catalog_ref"]["catalog_artifact"] == catalog_artifact.model_dump(mode="json")
    assert b'"disclosed_descriptors"' not in authority_writes[0]
    assert b'"authority_sha256"' not in authority_writes[0]
    assert {event.payload["schema_version"] for event in snapshots} == {"3.0"}
    assert len(
        {
            event.payload["authority_artifact"]["artifact_ref"]
            for event in snapshots
        }
    ) == 1
    assert all(
        not {
            "invocation",
            "frozen_envelope",
            "frozen_disclosure",
            "descriptor_sha256",
            "b04_effect_receipt",
            "authorization",
            "effect_start_verification",
        }.intersection(event.payload["record"])
        for event in snapshots
    )
    authority = next(
        artifact
        for artifact in snapshots[0].artifact_refs
        if artifact.media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE
    )
    assert authority.size_bytes == len(authority_writes[0])
    assert store.read_artifact(EXECUTION_ID, authority) == authority_writes[0]

    static_authority_reads: list[ArtifactRef] = []
    original_read_artifact = store.read_artifact

    def observe_static_authority_read(
        execution_id: str,
        artifact: ArtifactRef,
    ) -> bytes:
        if artifact.media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            static_authority_reads.append(artifact)
        return original_read_artifact(execution_id, artifact)

    monkeypatch.setattr(store, "read_artifact", observe_static_authority_read)
    seeded_authority = _read_b09_tool_attempt_authority(
        store=store,
        execution_id=EXECUTION_ID,
        artifact=authority,
    )
    assert seeded_authority.attempt_ref == attempt_ref
    assert static_authority_reads == []

    cold_cache = MemoryCache()
    monkeypatch.setattr(store, "_cached_live_value", cold_cache._cached_live_value)
    assert _read_b09_tool_attempt_authority(
        store=store,
        execution_id=EXECUTION_ID,
        artifact=authority,
    ).attempt_ref == attempt_ref
    assert _read_b09_tool_attempt_authority(
        store=store,
        execution_id=EXECUTION_ID,
        artifact=authority,
    ).attempt_ref == attempt_ref
    assert static_authority_reads == [authority]

    reopened = B03DurableToolAttemptLedger(
        store=TaskExecutionStore(tmp_path),
        execution_id=EXECUTION_ID,
    ).read(attempt_ref)
    assert reopened is not None
    assert reopened.call_result_pair == pair
    assert reopened.frozen_envelope == envelope
    assert reopened.frozen_disclosure == disclosure


@pytest.mark.parametrize(
    ("fault_stage", "expected_execute_count", "expected_state", "expected_phase"),
    [
        ("after_request_durable", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_reservation_durable", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_dispatch_claim_durable", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_dispatch_durable", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_executing_claim", 0, ToolAttemptState.OUTCOME_UNKNOWN, GatewayAttemptPhase.TERMINAL),
        ("after_backend_execute", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_canonical_artifact", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_result_committed", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
        ("after_settlement", 1, ToolAttemptState.SUCCEEDED, GatewayAttemptPhase.TERMINAL),
    ],
)
def test_b03_restart_recovers_each_open_phase_without_double_execution(
    tmp_path: Path,
    monkeypatch,
    fault_stage: str,
    expected_execute_count: int,
    expected_state: ToolAttemptState,
    expected_phase: GatewayAttemptPhase,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = f"tool-attempt-restart-{fault_stage.replace('_', '-')}"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, store = _artifact_service(tmp_path)
    budget = InMemoryToolBudgetAuthority()
    crashed = False

    def fault(stage: str) -> None:
        nonlocal crashed
        if stage == fault_stage and not crashed:
            crashed = True
            raise RuntimeError(f"crash:{fault_stage}")

    first = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match=f"crash:{fault_stage}"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    queries_before_restart = backend.query_count
    reloaded_store = TaskExecutionStore(tmp_path)
    cold_authority_writes: list[bytes] = []
    original_put_artifact = reloaded_store.put_artifact

    def observe_cold_authority_write(
        execution_id: str,
        content: bytes,
        *,
        media_type: str,
    ):
        if media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            cold_authority_writes.append(content)
        return original_put_artifact(
            execution_id,
            content,
            media_type=media_type,
        )

    monkeypatch.setattr(
        reloaded_store,
        "put_artifact",
        observe_cold_authority_write,
    )
    reloaded_ledger = B03DurableToolAttemptLedger(
        store=reloaded_store,
        execution_id=EXECUTION_ID,
    )
    open_record = reloaded_ledger.read(attempt_ref)
    assert open_record is not None
    assert open_record.frozen_envelope == envelope
    assert open_record.frozen_disclosure == disclosure

    recovered = UnifiedToolExecutionGateway(
        ledger=reloaded_ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(
            _artifact_service_for_store(reloaded_store)
        ),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 40,
    )
    pairs = recovered.recover_open_attempts()

    assert len(pairs) == 1
    pair = pairs[0]
    assert pair.attempt_ref == attempt_ref
    assert pair.projected_result.result.attempt_state is expected_state
    assert backend.execute_count == expected_execute_count
    if fault_stage in {"after_result_committed", "after_settlement"}:
        assert backend.query_count == queries_before_restart
    assert recovered.read_attempt(attempt_ref).phase is expected_phase
    assert cold_authority_writes == []

    final_ledger = B03DurableToolAttemptLedger(
        store=TaskExecutionStore(tmp_path),
        execution_id=EXECUTION_ID,
    )
    assert final_ledger.read(attempt_ref).phase is expected_phase


@pytest.mark.parametrize("cache_mode", ("cold", "live"))
def test_b03_terminal_replay_returns_existing_pair_without_backend_access(
    tmp_path: Path,
    monkeypatch,
    cache_mode,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-terminal-replay"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, store = _artifact_service(tmp_path)
    from tests.yichen_llm_workbench.v2.legacy_context_cache_fixture import MemoryCache

    cache = MemoryCache()
    if cache_mode == "live":
        monkeypatch.setattr(store, "_cached_live_value", cache._cached_live_value)
    budget = InMemoryToolBudgetAuthority()

    def fault(stage: str) -> None:
        if stage == "after_pair_durable":
            raise RuntimeError("crash:terminal")

    first = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="crash:terminal"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
    query_count = backend.query_count
    execute_count = backend.execute_count

    reloaded_store = TaskExecutionStore(tmp_path)
    if cache_mode == "live":
        import core.yichen_llm_workbench.v2.tools.execution_gateway as gateway_module

        monkeypatch.setattr(reloaded_store, "_cached_live_value", cache._cached_live_value)

        def no_rehydrate(*_args, **_kwargs):
            pytest.fail("accepted tool snapshots were hydrated again")

        monkeypatch.setattr(gateway_module, "_hydrate_b09_tool_attempt_fact", no_rehydrate)
    recovered = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=reloaded_store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(
            _artifact_service_for_store(reloaded_store)
        ),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 40,
    )
    assert recovered.recover_open_attempts() == ()
    pair = recovered.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    assert pair.projected_result.result.attempt_state is ToolAttemptState.SUCCEEDED
    assert backend.query_count == query_count
    assert backend.execute_count == execute_count == 1


def test_b03_durable_ledger_lists_closed_and_open_attempts_without_scope_leak(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    task_a = "task-b09-list-a"
    task_b = "task-b09-list-b"
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, task_a)
    _initialize_execution(store, task_b)

    def execute_attempt(
        target_store: TaskExecutionStore,
        execution_id: str,
        attempt_ref: str,
        *,
        stop_after_request: bool = False,
    ) -> None:
        _registry, envelope, disclosure = _registry_context(
            descriptor,
            execution_id=execution_id,
        )
        invocation, receipt, decision = _invocation(
            descriptor,
            envelope,
            disclosure,
            attempt_ref=attempt_ref,
            execution_id=execution_id,
        )

        def inject(stage: str) -> None:
            if stop_after_request and stage == "after_request_durable":
                raise ToolGatewayInjectedCrash(stage)

        gateway = UnifiedToolExecutionGateway(
            ledger=B03DurableToolAttemptLedger(
                store=target_store,
                execution_id=execution_id,
            ),
            budget_authority=InMemoryToolBudgetAuthority(),
            result_projector=ToolResultProjector(
                _artifact_service_for_store(target_store)
            ),
            backends={
                descriptor.descriptor_ref: _Backend(
                    descriptor.descriptor_ref,
                    _outcome(attempt_ref=attempt_ref),
                )
            },
            effect_start_verifier=_EffectVerifier(),
            clock=lambda: NOW + 30,
            fault_injector=inject,
        )
        if stop_after_request:
            with pytest.raises(ToolGatewayInjectedCrash):
                gateway.execute(
                    envelope=envelope,
                    disclosure=disclosure,
                    invocation=invocation,
                    effect_receipt=receipt,
                    authorization=decision,
                )
            return
        gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    execute_attempt(store, task_a, "z-open", stop_after_request=True)
    execute_attempt(store, task_a, "a-terminal")
    execute_attempt(store, task_b, "foreign-task")

    reopened = B03DurableToolAttemptLedger(
        store=TaskExecutionStore(tmp_path),
        execution_id=task_a,
    )
    attempts = reopened.list_attempts()
    assert tuple(item.invocation.attempt_ref for item in attempts) == (
        "a-terminal",
        "z-open",
    )
    assert tuple(item.phase for item in attempts) == (
        GatewayAttemptPhase.TERMINAL,
        GatewayAttemptPhase.REQUESTED,
    )
    assert tuple(
        item.invocation.attempt_ref for item in reopened.list_open_attempts()
    ) == ("z-open",)
    assert {item.invocation.execution_id for item in attempts} == {task_a}

    foreign_store = TaskExecutionStore(tmp_path / "foreign-root")
    _initialize_execution(foreign_store, task_a)
    execute_attempt(foreign_store, task_a, "foreign-root")
    assert tuple(
        item.invocation.attempt_ref for item in reopened.list_attempts()
    ) == ("a-terminal", "z-open")
    assert tuple(
        item.invocation.attempt_ref
        for item in B03DurableToolAttemptLedger(
            store=foreign_store,
            execution_id=task_a,
        ).list_attempts()
    ) == ("foreign-root",)

    foreign_snapshot = next(
        event
        for transaction in store.read_transactions(task_b)
        for event in transaction.events
        if event.event_type == "b09.tool_attempt.snapshot"
    )
    head = store.load_head(task_a)
    store.commit(
        task_a,
        (
                LedgerEvent.create(
                    event_id="event-b09-foreign-attempt-copy",
                    event_type=foreign_snapshot.event_type,
                    payload=foreign_snapshot.model_dump(mode="json")["payload"],
                task_execution_id=task_a,
                agent_owner=foreign_snapshot.agent_owner,
                occurred_at_unix_ms=NOW + 40,
                artifact_refs=foreign_snapshot.artifact_refs,
            ),
        ),
        expected_sequence=head.sequence,
        expected_generation=head.generation,
        idempotency_key="b09-foreign-attempt-copy",
        committed_at_unix_ms=NOW + 40,
    )
    with pytest.raises(
        ToolGatewayConflictError,
        match="tool Attempt event authority is invalid",
    ):
        reopened.list_attempts()


def test_restart_reverifies_protected_effect_before_backend_query(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-effect-reverify"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, store = _artifact_service(tmp_path)
    budget = InMemoryToolBudgetAuthority()

    def fault(stage: str) -> None:
        if stage == "after_dispatch_claim_durable":
            raise RuntimeError("crash:before-query")

    first = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        fault_injector=fault,
    )
    with pytest.raises(RuntimeError, match="crash:before-query"):
        first.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
    assert backend.query_count == backend.execute_count == 0

    reloaded_store = TaskExecutionStore(tmp_path)
    recovered = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=reloaded_store,
            execution_id=EXECUTION_ID,
        ),
        budget_authority=budget,
        result_projector=ToolResultProjector(
            _artifact_service_for_store(reloaded_store)
        ),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(reject=True),
        clock=lambda: NOW + 40,
    )
    with pytest.raises(ToolGatewayConflictError, match="was not verified"):
        recovered.recover_open_attempts()
    assert backend.query_count == backend.execute_count == backend.reconcile_count == 0


def test_production_b04_verifier_binds_exact_tool_intent_arguments_and_request() -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-exact-b04"
    tool_request = ToolInvocationRequest(
        step_id="step-1",
        tool_ref=descriptor.descriptor_ref,
        arguments={"message": "hello"},
    )
    intent = StepExecutionCursor(
        step_id="step-1",
        cursor_revision=1,
        kind=CursorKind.TOOL_INTENT,
        attempt_id=attempt_ref,
        request_sha256=canonical_sha256(tool_request),
        frozen_step_sha256="7" * 64,
        outcome_known=False,
    )
    lease_fence = EffectLeaseFence(
        task_execution_id=EXECUTION_ID,
        session_id="session-b04",
        lease_id="lease-b04",
        lease_owner_ref="main-agent-b04",
        generation=1,
        ledger_sequence=1,
        lease_deadline_unix_ms=NOW + 20_000,
    )
    effect_request = ToolEffectStartRequest(
        authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
        task_execution_id=EXECUTION_ID,
        command_id="command-b04-tool-exact",
        idempotency_key=attempt_ref,
        expected_head_sequence=1,
        expected_head_transaction_sha256="1" * 64,
        expected_generation=1,
        subject_ref="step-1",
        intent_ref=attempt_ref,
        intent_sha256=canonical_sha256(intent),
        start_deadline_unix_ms=NOW + 10_000,
        lease_fence=lease_fence,
        lease_owner_ref=lease_fence.lease_owner_ref,
    )
    effect_request_sha256 = canonical_sha256(effect_request)
    authorization_payload_sha256 = canonical_sha256(
        {
            "request_sha256": effect_request_sha256,
            "authorized_sequence": 2,
        }
    )
    protected_authorization = EffectStartAuthorization(
        command_id=effect_request.command_id,
        authority_ref=effect_request.authority_ref,
        kind="tool",
        task_execution_id=EXECUTION_ID,
        idempotency_key=attempt_ref,
        request=effect_request,
        request_sha256=effect_request_sha256,
        authorized_sequence=2,
        authorized_generation=1,
        trusted_now_unix_ms=NOW,
        authorization_deadline_unix_ms=effect_request.start_deadline_unix_ms,
        authorization_payload_sha256=authorization_payload_sha256,
        authorized_head_transaction_sha256="2" * 64,
    )
    sink_payload = {"attempt_ref": attempt_ref, "claimed": True}
    sink_claim = EffectStartSinkClaim(
        authority_ref=effect_request.authority_ref,
        kind="tool",
        task_execution_id=EXECUTION_ID,
        idempotency_key=attempt_ref,
        authorization_payload_sha256=authorization_payload_sha256,
        authorized_head_transaction_sha256="2" * 64,
        authorized_sequence=2,
        authorized_generation=1,
        trusted_now_unix_ms=NOW,
        authorization_deadline_unix_ms=effect_request.start_deadline_unix_ms,
        request_sha256=effect_request_sha256,
        sink_claim_ref="claim-b04-tool-exact",
        sink_claim_receipt=sink_payload,
        sink_claim_sha256=canonical_sha256(sink_payload),
        started_at_unix_ms=NOW,
    )
    effect_receipt = EffectStartReceipt(
        command_id=effect_request.command_id,
        authority_ref=effect_request.authority_ref,
        kind="tool",
        task_execution_id=EXECUTION_ID,
        idempotency_key=attempt_ref,
        authorization_payload_sha256=authorization_payload_sha256,
        authorized_head_transaction_sha256="2" * 64,
        authorized_sequence=2,
        authorized_generation=1,
        trusted_now_unix_ms=NOW,
        authorization_deadline_unix_ms=effect_request.start_deadline_unix_ms,
        request_sha256=effect_request_sha256,
        sink_claim=sink_claim,
        committed_sequence=3,
        resulting_generation=1,
        committed_lifecycle_state=TaskLifecycleState.ACTIVE,
        status="started",
        committed_head_transaction_sha256="3" * 64,
    )
    invocation = ToolGatewayInvocation.create(
        execution_id=EXECUTION_ID,
        owner=_owner(),
        generation=1,
        step_id="step-1",
        plan_item_id="plan-item-1",
        plan_revision_id="plan-revision-1",
        attempt_ref=attempt_ref,
        call_ref=f"call-{attempt_ref}",
        descriptor_ref=descriptor.descriptor_ref,
        task_envelope_sha256=envelope.envelope_sha256,
        step_disclosure_sha256=disclosure.disclosure_sha256,
        arguments={"message": "hello"},
        idempotency_key=attempt_ref,
        effect_intent_ref=attempt_ref,
        effect_intent_sha256=canonical_sha256(intent),
        effect_authorization_payload_sha256=authorization_payload_sha256,
        requested_at_unix_ms=NOW,
    )
    decision = ToolAuthorizationDecision.create(
        attempt_ref=attempt_ref,
        descriptor_ref=descriptor.descriptor_ref,
        allowed=True,
        policy_ref=envelope.policy_ref,
        reason_code="policy.allowed",
        decision_receipt_ref=f"decision-{attempt_ref}",
    )
    head_sha256 = "3" * 64
    lifecycle = SimpleNamespace(
        execution_id=EXECUTION_ID,
        head_sequence=3,
        head_transaction_sha256=head_sha256,
        generation=1,
        effect_start_receipts=(effect_receipt,),
        effect_start_authorizations=(protected_authorization,),
    )
    event_payload = StepCursorEventData(cursor=intent).model_dump(mode="json")
    domain = SimpleNamespace(
        head_sequence=3,
        head_transaction_sha256=head_sha256,
        generation=1,
        events=(
            SimpleNamespace(
                event_type=STEP_CURSOR_EVENT,
                payload=event_payload,
            ),
        ),
    )
    verifier = B04ToolEffectStartVerifier(
        _ProtectedEffectReader(lifecycle, domain)
    )

    verified = verifier.verify_tool_effect_start(
        invocation=invocation,
        effect_receipt=effect_receipt,
        authorization=decision,
    )
    assert verified is not None
    assert verified.tool_request_sha256 == canonical_sha256(tool_request)
    assert verified.arguments_sha256 == canonical_sha256({"message": "hello"})

    tampered_values = invocation.model_dump(
        mode="json",
        exclude={"request_sha256"},
    )
    tampered_values["owner"] = invocation.owner
    tampered_values["arguments"] = {"message": "changed after authorization"}
    tampered = ToolGatewayInvocation.create(**tampered_values)
    assert (
        verifier.verify_tool_effect_start(
            invocation=tampered,
            effect_receipt=effect_receipt,
            authorization=decision,
        )
        is None
    )


@pytest.mark.parametrize(
    "state",
    [
        ToolAttemptState.SUCCEEDED,
        ToolAttemptState.FAILED,
        ToolAttemptState.CANCELLED,
    ],
)
def test_known_backend_terminal_classes_close_durably(
    tmp_path: Path,
    state: ToolAttemptState,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = f"tool-attempt-{state.value}"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref, state=state),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    assert pair.projected_result.result.attempt_state is state
    assert pair.settlement.terminal_state == "settled"


def test_policy_rejection_is_typed_no_execution_with_explicit_zero_effect_usage(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-rejected"
    invocation, receipt, allowed = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    decision = ToolAuthorizationDecision.create(
        attempt_ref=attempt_ref,
        descriptor_ref=descriptor.descriptor_ref,
        allowed=False,
        policy_ref=envelope.policy_ref,
        reason_code="policy.denied",
        decision_receipt_ref="decision-rejected",
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    result = pair.projected_result.result
    assert result.attempt_state is ToolAttemptState.REJECTED
    assert result.executed is False
    assert pair.no_execution_evidence is not None
    assert (
        pair.no_execution_evidence.evidence_kind
        is NoExecutionEvidenceKind.POLICY_REJECTED
    )
    assert pair.measurement_binding.dispatch_ref is None
    known = pair.measurement_binding.cumulative_usage.known_values()
    for name in ("artifact_bytes", "model_projection_bytes", "ui_projection_bytes", "database_write_bytes"):
        assert known.pop(name) > 0
    assert all(value == 0 for value in known.values())
    assert backend.execute_count == 0


class _FixedCancellationSignal:
    def __init__(self, *, cancelled: bool, reason_code: str | None = None) -> None:
        self._cancelled = cancelled
        self.reason_code = reason_code

    def is_set(self) -> bool:
        return self._cancelled

    def checkpoint_deadline(self) -> None:
        return None


class _RecordingContextFactory:
    def __init__(self, *, cancel_execution_context: bool) -> None:
        self.cancel_execution_context = cancel_execution_context
        self.contexts = []
        self.wall_clock_high_water = DetachedToolWallClockHighWater()

    def create(self, request):
        context = DetachedToolExecutionContextFactory(
            wall_clock_high_water=self.wall_clock_high_water
        ).create(request)
        execution_context = len(self.contexts) == 0
        if execution_context:
            context = replace(
                context,
                cancellation=_FixedCancellationSignal(
                    cancelled=self.cancel_execution_context,
                    reason_code=(
                        "task_cancelled_before_tool_dispatch"
                        if self.cancel_execution_context
                        else None
                    ),
                ),
            )
        self.contexts.append(context)
        return context


class _MutableCancellationSignal:
    def __init__(self) -> None:
        self.cancelled = False
        self.reason_code = None

    def is_set(self) -> bool:
        return self.cancelled

    def checkpoint_deadline(self) -> None:
        return None

    def cancel(self) -> None:
        self.cancelled = True
        self.reason_code = "task_cancelled_during_receipt_query"


class _QueryCancellationContextFactory:
    def __init__(self, signal: _MutableCancellationSignal) -> None:
        self.signal = signal
        self.contexts = []
        self.wall_clock_high_water = DetachedToolWallClockHighWater()

    def create(self, request):
        context = DetachedToolExecutionContextFactory(
            wall_clock_high_water=self.wall_clock_high_water
        ).create(request)
        context = replace(context, cancellation=self.signal)
        self.contexts.append(context)
        return context


class _CancelDuringQueryBackend(_Backend):
    def __init__(self, *args, signal: _MutableCancellationSignal, **kwargs) -> None:
        super().__init__(*args, **kwargs)
        self.signal = signal

    def query(self, request, *, context):
        result = super().query(request, context=context)
        self.signal.cancel()
        return result


class _CancelledAtBackendEntry(_Backend):
    def __init__(self, *args, **kwargs) -> None:
        super().__init__(*args, **kwargs)
        self.execute_entry_count = 0

    def execute(self, request, *, context):
        context.assert_request(request)
        assert request.attempt_ref == self.outcome.attempt_ref
        self.execute_entry_count += 1
        self.execute_context = context
        context.raise_if_cancelled()
        raise AssertionError("cancelled backend entry reached business execution")


def test_gateway_preclaim_cancellation_closes_known_no_execution(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-cancelled-before-physical-dispatch"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    context_factory = _RecordingContextFactory(cancel_execution_context=True)
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )

    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    evidence = pair.no_execution_evidence
    assert evidence is not None
    assert (
        evidence.evidence_kind
        is NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH
    )
    assert evidence.reason_code == "task_cancelled_before_tool_dispatch"
    assert evidence.backend_outcome_sha256 is None
    assert pair.projected_result.result.attempt_state is ToolAttemptState.CANCELLED
    assert pair.projected_result.result.executed is False
    assert pair.settlement.terminal_state == "settled"
    assert backend.execute_count == 0
    assert len(context_factory.contexts) == 1


def test_gateway_cancellation_during_receipt_query_never_dispatches_or_executes(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-cancelled-during-receipt-query"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    signal = _MutableCancellationSignal()
    backend = _CancelDuringQueryBackend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
        signal=signal,
    )
    context_factory = _QueryCancellationContextFactory(signal)
    artifact_service, _store = _artifact_service(tmp_path)
    ledger = InMemoryToolAttemptLedger()
    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )

    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    record = ledger.read(attempt_ref)
    assert record is not None
    assert record.phase is GatewayAttemptPhase.TERMINAL
    assert record.dispatch is None
    assert backend.query_count == 1
    assert backend.execute_count == 0
    assert backend.query_context is context_factory.contexts[0]
    assert pair.settlement.terminal_state == "settled"
    assert pair.projected_result.result.executed is False
    assert pair.no_execution_evidence is not None
    assert pair.no_execution_evidence.evidence_kind is (
        NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH
    )
    assert pair.no_execution_evidence.reason_code == (
        "task_cancelled_during_receipt_query"
    )


@pytest.mark.parametrize(
    "cancel_stage",
    [
        "after_dispatch_claim_durable",
        "after_dispatch_durable",
        "deadline-after-dispatch",
        "after_executing_claim",
        "backend-entry-cancel",
    ],
)
def test_b03_cancellation_keeps_dispatch_liability_without_starting_execution(
    tmp_path: Path,
    cancel_stage: str,
) -> None:
    from core.yichen_llm_workbench.v2.tools.tool_attempt_codec import (
        _parse_b09_tool_attempt_fact,
    )
    from core.yichen_llm_workbench.v2.tools.tool_attempt_records import (
        TOOL_ATTEMPT_SNAPSHOT_EVENT,
    )

    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = f"tool-attempt-cancel-{cancel_stage.replace('_', '-')}"
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref=attempt_ref,
    )
    signal = _MutableCancellationSignal()
    context_factory = _QueryCancellationContextFactory(signal)
    backend_type = (
        _CancelledAtBackendEntry
        if cancel_stage == "backend-entry-cancel"
        else _Backend
    )
    backend = backend_type(
        descriptor.descriptor_ref, _outcome(attempt_ref=attempt_ref)
    )
    artifact_service, store = _artifact_service(tmp_path)
    ledger = B03DurableToolAttemptLedger(store=store, execution_id=EXECUTION_ID)
    # Only B03 persistence is real here; B06/effect/context authority is local fake.
    budget = InMemoryToolBudgetAuthority()
    reached = []

    def cancel_at_boundary(stage):
        if cancel_stage == "deadline-after-dispatch":
            if stage == "after_dispatch_durable":
                reached.append(cancel_stage)
                signal.cancel()
                signal.reason_code = "tool_deadline_elapsed"
            return
        if cancel_stage == "backend-entry-cancel":
            if stage == "after_executing_claim":
                reached.append(cancel_stage)
                signal.cancel()
            return
        if stage != cancel_stage:
            return
        reached.append(stage)
        signal.cancel()
        if stage == "after_executing_claim":
            raise RuntimeError("owner-stopped-after-execution-claim")

    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        clock=lambda: NOW + 30,
        fault_injector=cancel_at_boundary,
    )
    call = {
        "envelope": envelope,
        "disclosure": disclosure,
        "invocation": invocation,
        "effect_receipt": receipt,
        "authorization": decision,
    }
    first_pair = None
    if cancel_stage == "after_executing_claim":
        with pytest.raises(RuntimeError, match="owner-stopped-after-execution-claim"):
            gateway.execute(**call)
    else:
        first_pair = gateway.execute(**call)
    assert reached == [cancel_stage]
    assert signal.is_set() and backend.execute_count == 0

    reloaded_store = TaskExecutionStore(tmp_path)
    reloaded_ledger = B03DurableToolAttemptLedger(
        store=reloaded_store, execution_id=EXECUTION_ID,
    )
    before_recovery = reloaded_ledger.read(attempt_ref)
    assert before_recovery is not None
    before_dispatch = cancel_stage in {
        "after_dispatch_claim_durable", "after_dispatch_durable", "deadline-after-dispatch",
    }
    if before_dispatch:
        assert before_recovery.phase is GatewayAttemptPhase.TERMINAL
        assert (before_recovery.dispatch is None) is (cancel_stage == "after_dispatch_claim_durable")
    else:
        assert before_recovery.dispatch is not None
        assert before_recovery.phase is (
            GatewayAttemptPhase.EXECUTING
            if cancel_stage == "after_executing_claim"
            else GatewayAttemptPhase.OUTCOME_UNKNOWN
        )
    recovered = UnifiedToolExecutionGateway(
        ledger=reloaded_ledger,
        budget_authority=budget,
        result_projector=ToolResultProjector(_artifact_service_for_store(reloaded_store)),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        clock=lambda: NOW + 40,
    )
    if cancel_stage == "after_executing_claim":
        def reject_query(*args, **kwargs):
            raise AssertionError("cancel drain must not requery an unaccepted backend result")
        backend.query = reject_query
        recovered_pairs = recovered.recover_open_attempts(reconcile_unknown=False)
    else:
        recovered_pairs = recovered.recover_open_attempts()
    if before_dispatch:
        assert recovered_pairs == ()
        pair = first_pair
    else:
        (pair,) = recovered_pairs
        if first_pair is not None:
            assert pair == first_pair
    assert pair is not None
    if cancel_stage == "backend-entry-cancel":
        assert first_pair == pair
        assert backend.execute_entry_count == 1
        assert backend.execute_context is context_factory.contexts[0]
    result = pair.projected_result.result
    if before_dispatch:
        assert result.attempt_state is ToolAttemptState.CANCELLED
        assert result.executed is False
        assert pair.no_execution_evidence is not None
        assert pair.no_execution_evidence.evidence_kind is (
            NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH
        )
        assert pair.measurement_binding.dispatch_ref == (
            None if before_recovery.dispatch is None else before_recovery.dispatch.dispatch_ref
        )
        assert pair.measurement_binding.cumulative_usage.unknown_dimensions() == ()
        assert pair.settlement.terminal_state == "settled"
        assert result.error is not None
        if cancel_stage == "deadline-after-dispatch":
            assert result.error.code == "llm.tool_deadline_elapsed"
            assert result.retryable and result.retry_after_unix_ms is not None
    else:
        assert result.attempt_state is ToolAttemptState.OUTCOME_UNKNOWN
        assert result.executed is None and result.outcome_known is False
        assert pair.no_execution_evidence is None
        assert pair.measurement_binding.no_execution_evidence_ref is None
        assert pair.measurement_binding.dispatch_ref == before_recovery.dispatch.dispatch_ref
        assert pair.measurement_binding.cumulative_usage.unknown_dimensions()
        assert all(
            item.source_kind is not MeasurementSourceKind.LOCAL_NO_EXECUTION
            for item in pair.measurement_binding.provenance
        )
        assert pair.settlement.terminal_state == "unknown_liability"
        assert pair.settlement.responsibility_receipt_ref is not None

    terminal = reloaded_ledger.read(attempt_ref)
    assert terminal is not None and terminal.phase is GatewayAttemptPhase.TERMINAL
    assert terminal.dispatch == before_recovery.dispatch
    facts = [
        _parse_b09_tool_attempt_fact(event.payload)
        for transaction in reloaded_store.read_transactions(EXECUTION_ID)
        for event in transaction.events if event.event_type == TOOL_ATTEMPT_SNAPSHOT_EVENT
    ]
    assert all(fact.attempt_ref == attempt_ref for fact in facts)
    phases = [fact.record.phase for fact in facts]
    assert (GatewayAttemptPhase.EXECUTING in phases) is (
        cancel_stage in {"after_executing_claim", "backend-entry-cancel"}
    )
    observations = backend.query_count, backend.reconcile_count
    assert recovered.recover_open_attempts() == ()
    assert (backend.query_count, backend.reconcile_count) == observations
    assert backend.execute_count == 0
    if cancel_stage == "backend-entry-cancel":
        assert backend.execute_entry_count == 1


def test_gateway_freezes_backend_deadline_from_shared_high_water(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-high-water-deadline"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    ledger = InMemoryToolAttemptLedger()
    high_water = DetachedToolWallClockHighWater(lambda: 50_000)

    def fault(stage: str) -> None:
        if stage == "after_dispatch_claim_durable":
            raise RuntimeError("freeze backend request")

    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        wall_clock_high_water=high_water,
        clock=lambda: NOW + 30,
        fault_injector=fault,
        allow_volatile_test_ledger=True,
    )

    with pytest.raises(RuntimeError, match="freeze backend request"):
        gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    record = ledger.read(attempt_ref)
    assert record is not None and record.backend_request is not None
    assert record.backend_request.deadline_unix_ms == (
        50_000 + descriptor.timeout_ms
    )


def test_gateway_checkpoints_elapsed_time_when_backend_raises_original_error(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-backend-error-checkpoint"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    monotonic_ns = [1_000_000_000]
    original_error = RuntimeError("backend failed after elapsed work")

    class _ActiveLifecycle:
        def read_lifecycle_view(self, execution_id: str):
            return SimpleNamespace(
                execution_id=execution_id,
                generation=1,
                task_execution=SimpleNamespace(
                    lifecycle_state=TaskLifecycleState.ACTIVE,
                ),
            )

    class _RaisingBackend(_Backend):
        def query(self, request, *, context):
            context.assert_request(request)
            monotonic_ns[0] += 400_000_000
            raise original_error

    high_water = DetachedToolWallClockHighWater(lambda: NOW)
    context_factory = TaskToolExecutionContextFactory(
        lifecycle_reader=_ActiveLifecycle(),
        materializer=object(),
        wall_clock_high_water=high_water,
        monotonic_ns=lambda: monotonic_ns[0],
    )
    backend = _RaisingBackend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        wall_clock_high_water=high_water,
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )

    with pytest.raises(RuntimeError) as raised:
        gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    assert raised.value is original_error
    assert high_water.observed_wall_clock_high_water(EXECUTION_ID) == NOW + 400


def test_gateway_preclaim_and_execute_share_one_request_context(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-one-execute-context"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
    )
    context_factory = _RecordingContextFactory(cancel_execution_context=False)
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=context_factory,
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )

    gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    assert len(context_factory.contexts) == 1
    assert backend.query_context is context_factory.contexts[0]
    assert backend.execute_context is context_factory.contexts[0]


def test_gateway_binds_backend_confirmed_not_started_to_exact_receipt(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-backend-confirmed-not-started"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    receipt_ref = f"host-receipt-{attempt_ref}"
    outcome = ToolBackendOutcome.create(
        attempt_ref=attempt_ref,
        result_ref=f"result-{attempt_ref}-not-started",
        state=ToolAttemptState.FAILED,
        disposition=ToolExecutionDisposition.NOT_EXECUTED,
        executed=False,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        retryable=False,
        retry_after_unix_ms=None,
        receipt_ref=None,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=None,
        payload={
            "status": "failed",
            "failure_code": "llm.host.cancelled_before_worker_start",
        },
        media_type="application/json",
        encoding=ArtifactEncoding.CANONICAL_JSON,
        cumulative_usage=MeasuredBudgetVector.known_zero(),
        measurement_provenance=(
            _provenance(
                attempt_ref=attempt_ref,
                receipt_ref=receipt_ref,
            ),
        ),
        error=ErrorEnvelope(
            code="llm.host.cancelled_before_worker_start",
            message="the managed host confirmed that its worker did not start",
            retryable=False,
            details={},
            cause_ref=None,
        ),
        completed_at_unix_ms=NOW + 20,
    )
    backend = _Backend(descriptor.descriptor_ref, outcome)
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )

    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    evidence = pair.no_execution_evidence
    assert evidence is not None
    assert (
        evidence.evidence_kind
        is NoExecutionEvidenceKind.BACKEND_CONFIRMED_NOT_STARTED
    )
    assert evidence.backend_outcome_sha256 == outcome.outcome_sha256
    assert pair.measurement_binding.dispatch_ref is not None
    assert pair.projected_result.result.executed is False
    assert pair.settlement.terminal_state == "settled"


def test_outcome_unknown_retains_responsibility_and_reconciles_same_attempt(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-unknown"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    unknown = _outcome(
        attempt_ref=attempt_ref,
        state=ToolAttemptState.OUTCOME_UNKNOWN,
    )
    known = _outcome(attempt_ref=attempt_ref)
    backend = _Backend(
        descriptor.descriptor_ref,
        unknown,
        reconciled=known,
    )
    artifact_service, _store = _artifact_service(tmp_path)
    gateway = UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    unresolved = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    assert unresolved.settlement.terminal_state == "unknown_liability"
    assert unresolved.projected_result.result.measured_usage is not None
    assert (
        unresolved.projected_result.result.measured_usage.page_reads.state.value
        == "unknown"
    )
    forged_result = unresolved.projected_result.result.model_copy(
        update={"measured_usage": MeasuredBudgetVector.known_zero()}
    )
    with pytest.raises(ValidationError, match="lossless measurement"):
        unresolved.projected_result.model_copy(update={"result": forged_result})
    assert unresolved.settlement.responsibility_receipt_ref is not None
    unresolved_cursor = tool_terminal_cursor_binding(unresolved)
    assert unresolved_cursor.settlement.terminal_state == "unknown_liability"

    resolved = gateway.reconcile(
        envelope=envelope,
        disclosure=disclosure,
        attempt_ref=attempt_ref,
    )
    assert resolved.attempt_ref == unresolved.attempt_ref
    assert resolved.reconciliation_of_pair_ref == unresolved.pair_ref
    assert resolved.settlement.reconciliation_of == unresolved.settlement.settlement_ref
    assert resolved.settlement.terminal_state == "settled"
    record = gateway.read_attempt(attempt_ref)
    assert record.phase is GatewayAttemptPhase.TERMINAL
    measurement = resolved.measurement_binding
    assert measurement.responsibility_receipt_ref == unresolved.settlement.responsibility_receipt_ref
    verifier = ToolUsageMeasurementVerifier(gateway._ledger)
    verified = verifier.verify_usage_measurement(
        measurement_binding=measurement,
        cumulative_usage=measurement.cumulative_usage,
        usage_receipt_ref=measurement.provenance[0].source_receipt_ref,
        responsibility_receipt_ref=measurement.responsibility_receipt_ref,
        disposition=SettlementDisposition.RECONCILED,
        reservation=SimpleNamespace(
            reservation_id=record.reservation.reservation_id,
            reservation_sha256=record.reservation.reservation_sha256,
        ),
        dispatch=SimpleNamespace(
            dispatch_ref=record.dispatch.dispatch_ref,
            dispatch_sha256=record.dispatch.dispatch_sha256,
            effect_authorization_receipt_ref=record.dispatch.effect_receipt_ref,
        ),
        view=SimpleNamespace(execution_id=EXECUTION_ID, generation=1),
    )
    assert verified is not None and verified.matches(measurement)


def _gateway_with_backend(tmp_path: Path, descriptor, backend):
    artifact_service, _store = _artifact_service(tmp_path)
    return UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )


def test_package_host_query_failure_closes_without_physical_execution(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-package-host-failure"
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref=attempt_ref,
    )
    backend = _FailingBackend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
        query_error=GenericPackageHostError("query rejected"),
        execute_error=GenericPackageHostError("execute rejected"),
    )
    gateway = _gateway_with_backend(tmp_path, descriptor, backend)

    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    result = pair.projected_result.result
    assert backend.query_count == 1 and backend.execute_count == 0
    record = gateway.read_attempt(attempt_ref)
    assert record.phase is GatewayAttemptPhase.TERMINAL
    assert pair.settlement.terminal_state == "settled"
    assert result.attempt_state is ToolAttemptState.FAILED
    assert result.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert result.outcome_known is True and result.executed is False
    assert result.error is not None and result.error.code == GenericPackageHostError.code
    assert pair.no_execution_evidence is not None
    assert pair.no_execution_evidence.evidence_kind is (
        NoExecutionEvidenceKind.BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH
    )
    assert record.dispatch is None
    assert record.backend_outcome.cumulative_usage == MeasuredBudgetVector.known_zero()


def test_package_host_failure_during_reconcile_preserves_unknown_attempt(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-package-host-reconcile-failure"
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref=attempt_ref,
    )
    backend = _FailingBackend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
        execute_error=GenericPackageHostError("execute rejected"),
        reconcile_error=GenericPackageHostError("reconcile rejected"),
    )
    gateway = _gateway_with_backend(tmp_path, descriptor, backend)
    original = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )

    unresolved = gateway.reconcile(
        envelope=envelope,
        disclosure=disclosure,
        attempt_ref=attempt_ref,
    )

    assert unresolved == original
    assert backend.execute_count == 1 and backend.reconcile_count == 1
    assert gateway.read_attempt(attempt_ref).phase is GatewayAttemptPhase.OUTCOME_UNKNOWN
    assert original.projected_result.result.executed is None
    assert original.projected_result.result.outcome_known is False
    assert original.projected_result.result.measured_usage.unknown_dimensions()


def test_unanticipated_backend_exception_still_escapes_gateway(tmp_path: Path) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-programming-error"
    invocation, receipt, decision = _invocation(
        descriptor, envelope, disclosure, attempt_ref=attempt_ref,
    )
    backend = _FailingBackend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref),
        execute_error=RuntimeError("unexpected backend defect"),
    )
    gateway = _gateway_with_backend(tmp_path, descriptor, backend)

    with pytest.raises(RuntimeError, match="unexpected backend defect"):
        gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )

    assert backend.query_count == 1 and backend.execute_count == 1
    assert gateway.read_attempt(attempt_ref).phase is GatewayAttemptPhase.EXECUTING


def _terminalization_case(
    tmp_path: Path,
    *,
    attempt_ref: str,
    state: ToolAttemptState = ToolAttemptState.OUTCOME_UNKNOWN,
    cumulative_usage: MeasuredBudgetVector | None = None,
):
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(attempt_ref=attempt_ref, state=state, cumulative_usage=cumulative_usage),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    ledger = InMemoryToolAttemptLedger()
    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    return gateway, ledger, backend, pair


def test_attempt_state_advance_reuses_authority_and_hashes_record_once(
    tmp_path: Path, monkeypatch,
) -> None:
    from jsonschema import Draft202012Validator
    from core.yichen_llm_workbench.v2.tools import tool_attempt_records

    attempt_ref = "tool-attempt-resident-state"
    gateway, _ledger, _backend, _pair = _terminalization_case(
        tmp_path, attempt_ref=attempt_ref, state=ToolAttemptState.SUCCEEDED,
    )
    record = gateway.read_attempt(attempt_ref)
    full_record_hashes = []
    original_hash = tool_attempt_records.canonical_sha256

    def counted_hash(value):
        if isinstance(value, dict) and "record_revision" in value:
            assert "authority" not in value
            assert "frozen_envelope" not in value
            assert "frozen_disclosure" not in value
            assert "authority_sha256" in value
            full_record_hashes.append(value["record_revision"])
        return original_hash(value)

    def unexpected_schema_check(*_args, **_kwargs):
        raise AssertionError("state updates must not rebuild tool Schema contracts")

    with monkeypatch.context() as patch:
        patch.setattr(tool_attempt_records, "canonical_sha256", counted_hash)
        patch.setattr(Draft202012Validator, "check_schema", unexpected_schema_check)
        updated = record.advance(updated_at_unix_ms=record.updated_at_unix_ms + 1)
    assert updated.frozen_envelope is record.frozen_envelope
    assert updated.authority is record.authority
    assert updated.frozen_disclosure is record.frozen_disclosure
    assert updated.invocation is record.invocation
    assert updated.record_revision == record.record_revision + 1
    assert full_record_hashes == [updated.record_revision]
    restored = type(record).model_validate_json(updated.model_dump_json())
    assert restored == updated
    with pytest.raises(ValueError, match="static authority"):
        record.advance(
            updated_at_unix_ms=record.updated_at_unix_ms + 1,
            invocation=record.invocation,
        )
    corrupted = updated.model_dump(mode="json")
    corrupted["record_sha256"] = "0" * 64
    with pytest.raises(ValueError, match="digest does not match"):
        type(record).model_validate_json(json.dumps(corrupted))

    legacy = updated.model_dump(mode="json", exclude={"authority", "record_schema_version", "record_sha256"})
    authority = updated.authority.model_dump(mode="json")
    legacy.update({name: authority[name] for name in tool_attempt_records._ATTEMPT_AUTHORITY_FIELDS})
    legacy["record_sha256"] = canonical_tool_sha256(legacy)
    legacy_wire = json.dumps(legacy, sort_keys=True, separators=(",", ":"))
    cold = type(record).model_validate_json(legacy_wire)
    assert cold.record_schema_version == "1.0"
    assert cold.model_dump(mode="json") == legacy
    upgraded = cold.advance(updated_at_unix_ms=cold.updated_at_unix_ms + 1)
    assert upgraded.record_schema_version == "2.0"
    assert upgraded.authority is cold.authority
    assert type(record).model_validate_json(upgraded.model_dump_json()) == upgraded


@pytest.mark.parametrize("state", [ToolAttemptState.SUCCEEDED, ToolAttemptState.FAILED])
def test_known_result_with_unknown_usage_closes_without_reclassifying_result(tmp_path, state):
    gateway, ledger, backend, pair = _terminalization_case(
        tmp_path, attempt_ref="known-result-unknown-usage", state=state,
        cumulative_usage=MeasuredBudgetVector.unknown_all(),
    )
    result = gateway.complete_unknown_result(pair)
    assert result == pair and pair.settlement.terminal_state == "unknown_liability"
    assert ledger.read(pair.attempt_ref).phase is GatewayAttemptPhase.TERMINAL
    assert result.projected_result.result.attempt_state is state
    step_result = B05ToolExecutionPortAdapter._step_result(pair=result, request_sha256=pair.request_sha256)
    assert step_result.state == "completed"
    assert backend.execute_count == 1 and backend.reconcile_count == 0


def test_unknown_result_is_delivered_without_retry_and_repeated_effect_is_rejected(tmp_path):
    from core.yichen_llm_workbench.v2.tools.result_projection import tool_result_feedback
    from core.yichen_llm_workbench.v2.tool_runtime import KernelChildToolExecutionPort

    gateway, ledger, backend, original = _terminalization_case(tmp_path, attempt_ref="unknown-delivery")
    pair = gateway.complete_unknown_result(original)
    assert pair == original
    assert ledger.read(pair.attempt_ref).phase is GatewayAttemptPhase.TERMINAL
    assert backend.execute_count == 1 and backend.reconcile_count == 0
    feedback = tool_result_feedback(pair.projected_result.result)
    assert feedback["error"]["code"] == "llm.tool_outcome_unknown"
    assert feedback["outcome_known"] is False and feedback["executed"] is None
    assert KernelChildToolExecutionPort._model_result(gateway, pair)["tool_feedback"] == feedback

    record = ledger.read(pair.attempt_ref)
    descriptor = record.frozen_envelope.descriptor(record.invocation.descriptor_ref)
    invocation, receipt, decision = _invocation(
        descriptor, record.frozen_envelope, record.frozen_disclosure,
        attempt_ref="repeated-unknown-effect",
    )
    rejected = gateway.execute(
        envelope=record.frozen_envelope, disclosure=record.frozen_disclosure,
        invocation=invocation, effect_receipt=receipt, authorization=decision,
    )
    result = rejected.projected_result.result
    assert result.outcome_known and result.executed is False
    assert result.error.code == "llm.tool_previous_outcome_unknown"
    assert backend.execute_count == 1


def test_main_context_receives_tool_error_without_rewriting_business_projection(tmp_path):
    from core.yichen_llm_workbench.v2.compaction import (
        AtomicContextExchange, AtomicExchangeKind, AtomicExchangeTerminalState,
    )
    from core.yichen_llm_workbench.v2.context import _working_group_candidates
    from core.yichen_llm_workbench.v2.tools.result_projection import tool_result_feedback

    gateway, _ledger, _backend, pair = _terminalization_case(tmp_path, attempt_ref="main-error-feedback")
    projected = pair.projected_result
    bundle = projected.artifact_bundle
    descriptor = bundle.descriptor
    exchange = AtomicContextExchange(
        exchange_id=pair.pair_ref, exchange_kind=AtomicExchangeKind.TOOL,
        call_ref=pair.call_ref, call_sha256=pair.request_sha256,
        result_ref=descriptor.result_ref, result_sha256=projected.projected_result_sha256,
        terminal_state=AtomicExchangeTerminalState.OUTCOME_UNKNOWN,
        raw_content_sha256=descriptor.artifact.sha256, projection_bundle=bundle,
        canonical_artifact_commits=projected.canonical_artifact_commits,
        provenance_refs=projected.context_provenance_refs(),
        artifact_refs=projected.context_artifact_refs(), receipt_ref=descriptor.receipt_ref,
        closed_sequence=1, tool_feedback=tool_result_feedback(projected.result),
    )
    facts = SimpleNamespace(
        execution_id=EXECUTION_ID, semantic_checkpoint=None,
        atomic_exchanges=(exchange,), pending_child_results=(),
    )
    groups = _working_group_candidates(
        facts, artifact_store=gateway._projector._artifact_service._artifact_store,
    )
    result = groups[0][2]["result"]
    assert result["tool_feedback"]["error"]["code"] == "llm.tool_outcome_unknown"
    assert result["model_projection"]["content"] == bundle.model.payload


def test_startup_unknown_liability_terminalization_closes_without_redispatch(
    tmp_path: Path,
) -> None:
    attempt_ref = "tool-attempt-terminalize-unknown"
    gateway, _ledger, backend, pair = _terminalization_case(
        tmp_path,
        attempt_ref=attempt_ref,
    )
    before = (
        backend.query_count,
        backend.execute_count,
        backend.reconcile_count,
    )

    (terminal,) = gateway.recover_open_attempts()

    assert terminal == pair
    assert gateway.read_attempt(attempt_ref).phase is GatewayAttemptPhase.TERMINAL
    assert (backend.query_count, backend.execute_count) == before[:2]
    assert backend.reconcile_count == before[2] + 1


def test_startup_unknown_liability_terminalization_is_idempotent(
    tmp_path: Path,
) -> None:
    attempt_ref = "tool-attempt-terminalize-idempotent"
    gateway, _ledger, backend, pair = _terminalization_case(
        tmp_path,
        attempt_ref=attempt_ref,
    )

    (first,) = gateway.recover_open_attempts()
    first_record = gateway.read_attempt(attempt_ref)
    assert first_record is not None
    before = (
        first_record.record_revision,
        backend.query_count,
        backend.execute_count,
        backend.reconcile_count,
    )
    assert gateway.recover_open_attempts() == ()
    replay = gateway.read_attempt(attempt_ref).call_result_pair
    replay_record = gateway.read_attempt(attempt_ref)

    assert first == replay == pair
    assert replay_record is not None
    assert (
        replay_record.record_revision,
        backend.query_count,
        backend.execute_count,
        backend.reconcile_count,
    ) == before


def test_startup_unknown_liability_terminalization_rejects_missing_responsibility(
    tmp_path: Path,
) -> None:
    attempt_ref = "tool-attempt-terminalize-missing-responsibility"
    gateway, ledger, _backend, pair = _terminalization_case(
        tmp_path,
        attempt_ref=attempt_ref,
    )
    record = gateway.read_attempt(attempt_ref)
    assert record is not None
    forged_settlement = type(pair.settlement).model_construct(
        **{
            **pair.settlement.__dict__,
            "responsibility_receipt_ref": None,
        }
    )
    forged_pair = type(pair).model_construct(
        **{
            **pair.__dict__,
            "accounting": type(pair.accounting).model_construct(
                **{
                    **pair.accounting.__dict__,
                    "settlement": forged_settlement,
                }
            ),
        }
    )
    assert forged_pair.settlement.responsibility_receipt_ref is None
    ledger._records[attempt_ref] = type(record).model_construct(
        **{
            **record.__dict__,
            "call_result_pair": forged_pair,
        }
    )

    with pytest.raises(ToolGatewayConflictError):
        gateway.recover_open_attempts()

    assert ledger.read(attempt_ref).phase is GatewayAttemptPhase.OUTCOME_UNKNOWN


def test_startup_unknown_liability_terminalization_ignores_known_outcome(
    tmp_path: Path,
) -> None:
    attempt_ref = "tool-attempt-terminalize-known"
    gateway, _ledger, backend, _pair = _terminalization_case(
        tmp_path,
        attempt_ref=attempt_ref,
        state=ToolAttemptState.SUCCEEDED,
    )
    before = (
        backend.query_count,
        backend.execute_count,
        backend.reconcile_count,
    )

    assert gateway.recover_open_attempts() == ()

    assert gateway.read_attempt(attempt_ref).phase is GatewayAttemptPhase.TERMINAL
    assert (
        backend.query_count,
        backend.execute_count,
        backend.reconcile_count,
    ) == before


def test_unknown_measurement_cannot_be_rewritten_as_zero() -> None:
    cumulative = MeasuredBudgetVector.from_known(tool_cost_units=3)
    assert cumulative.page_reads.state.value == "unknown"
    provenance = _provenance(
        attempt_ref="attempt-measurement",
        receipt_ref="receipt-measurement",
    )
    values = {
        "schema_version": "1.0",
        "authority_ref": "workbench:v2:tool-execution-gateway",
        "execution_id": EXECUTION_ID,
        "generation": 1,
        "reservation_id": "reservation-measurement",
        "reservation_sha256": "1" * 64,
        "dispatch_ref": "dispatch-measurement",
        "dispatch_sha256": "2" * 64,
        "effect_receipt_ref": "effect-measurement",
        "effect_receipt_sha256": "3" * 64,
        "attempt_ref": "attempt-measurement",
        "result_ref": "result-measurement",
        "result_sha256": "4" * 64,
        "cumulative_usage": cumulative,
        "provenance": (provenance,),
        "no_execution_evidence_ref": None,
        "no_execution_evidence_sha256": None,
        "responsibility_receipt_ref": "responsibility-measurement",
    }
    binding = UsageMeasurementBinding(
        **values,
        binding_sha256=canonical_tool_sha256(values),
    )
    with pytest.raises(ValidationError):
        binding.model_copy(
            update={"cumulative_usage": MeasuredBudgetVector.known_zero()}
        )


def test_tool_measurement_authority_derives_disposition_and_rejects_unknown_to_zero(
    tmp_path: Path,
) -> None:
    descriptor = _common_descriptor()
    _registry, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "tool-attempt-partial-measurement"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
    )
    cumulative = MeasuredBudgetVector.from_known(
        tool_cost_units=1,
        artifact_bytes=2,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(
            attempt_ref=attempt_ref,
            cumulative_usage=cumulative,
        ),
    )
    artifact_service, _store = _artifact_service(tmp_path)
    ledger = InMemoryToolAttemptLedger()
    gateway = UnifiedToolExecutionGateway(
        ledger=ledger,
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(artifact_service),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    record = ledger.read(attempt_ref)
    assert record is not None
    assert record.reservation is not None
    assert record.dispatch is not None
    measurement = pair.measurement_binding
    reservation = SimpleNamespace(
        reservation_id=record.reservation.reservation_id,
        reservation_sha256=record.reservation.reservation_sha256,
    )
    dispatch = SimpleNamespace(
        dispatch_ref=record.dispatch.dispatch_ref,
        dispatch_sha256=record.dispatch.dispatch_sha256,
        effect_authorization_receipt_ref=record.dispatch.effect_receipt_ref,
    )
    view = SimpleNamespace(execution_id=EXECUTION_ID, generation=1)
    verifier = ToolUsageMeasurementVerifier(ledger)
    call = {
        "measurement_binding": measurement,
        "cumulative_usage": measurement.cumulative_usage,
        "usage_receipt_ref": measurement.provenance[0].source_receipt_ref,
        "responsibility_receipt_ref": measurement.responsibility_receipt_ref,
        "disposition": SettlementDisposition.EXECUTED_NO_EFFECT,
        "reservation": reservation,
        "dispatch": dispatch,
        "view": view,
    }

    verified = verifier.verify_usage_measurement(**call)
    assert verified is not None and verified.matches(measurement)
    assert verified.responsibility_receipt_ref is not None
    assert cumulative.wall_time_ms.state.value == "unknown"
    usage_observation = verifier.verify_usage_measurement(
        **{
            **call,
            "responsibility_receipt_ref": None,
            "disposition": None,
        }
    )
    assert usage_observation is not None
    assert (
        usage_observation.responsibility_receipt_ref
        == measurement.responsibility_receipt_ref
    )
    assert (
        verifier.verify_usage_measurement(
            **{**call, "disposition": SettlementDisposition.FAILED}
        )
        is None
    )


    assert (
        verifier.verify_usage_measurement(
            **{**call, "responsibility_receipt_ref": "caller-forged-owner"}
        )
        is None
    )
    assert (
        verifier.verify_usage_measurement(
            **{**call, "responsibility_receipt_ref": None}
        )
        is None
    )
    zeroed = MeasuredBudgetVector.known_zero(
        tool_cost_units=1,
        artifact_bytes=2,
    )
    forged_binding = _rebind_usage(
        measurement,
        cumulative_usage=zeroed,
    )
    assert (
        verifier.verify_usage_measurement(
            **{
                **call,
                "measurement_binding": forged_binding,
                "cumulative_usage": zeroed,
            }
        )
        is None
    )


def test_task_routed_tool_verifier_keeps_same_attempt_ref_isolated_by_execution(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    descriptor = _common_descriptor()
    admission, store, _allocator, scheduler = _controller(
        tmp_path,
        catalog=NameCatalog.load_managed(),
    )
    execution_ids = tuple(
        response.execution_id
        for response in (
            admission.submit(
                _request(key="b09-router-a"),
                origin=_origin(),
            ),
            admission.submit(
                _request(key="b09-router-b"),
                origin=_origin(),
            ),
        )
        if response.execution_id is not None
    )
    assert len(execution_ids) == 2
    _complete_store_startup_handoff(store)
    leases = MainSessionLeaseManager(store, wall_clock=lambda: NOW)
    dispatched = tuple(
        scheduler.dispatch_next(
            leases,
            lease_owner_ref=f"worker-{ordinal}",
            observed_wall_clock_unix_ms=NOW,
        )
        for ordinal in range(2)
    )
    assert {item.task_execution_id for item in dispatched if item is not None} == set(
        execution_ids
    )
    lifecycle = LifecycleController(store)

    pairs = {}
    records = {}
    for execution_id in execution_ids:
        canonical = lifecycle.read_lifecycle_view(execution_id)
        _registry, envelope, disclosure = _registry_context(
            descriptor,
            execution_id=execution_id,
        )
        invocation, receipt, decision = _invocation(
            descriptor,
            envelope,
            disclosure,
            attempt_ref="shared-attempt-ref",
            execution_id=execution_id,
            owner=AgentExecutionOwner(
                task_execution_id=execution_id,
                identity=canonical.main_agent.identity,
            ),
        )
        ledger = B03DurableToolAttemptLedger(
            store=store,
            execution_id=execution_id,
        )
        gateway = UnifiedToolExecutionGateway(
            ledger=ledger,
            budget_authority=InMemoryToolBudgetAuthority(),
            result_projector=ToolResultProjector(
                _artifact_service_for_store(store)
            ),
            backends={
                descriptor.descriptor_ref: _Backend(
                    descriptor.descriptor_ref,
                    _outcome(attempt_ref="shared-attempt-ref"),
                )
            },
            effect_start_verifier=_EffectVerifier(),
            clock=lambda: NOW + 30,
        )
        pairs[execution_id] = gateway.execute(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=receipt,
            authorization=decision,
        )
        records[execution_id] = ledger.read("shared-attempt-ref")

    router = B03TaskRoutedToolVerifierPorts(
        store=store,
        lifecycle_reader=lifecycle,
    )
    ports = compose_b09_b06_verifier_ports(
        store=store,
        lifecycle_reader=lifecycle,
    )
    assert len({id(item) for item in ports.values()}) == 1
    with pytest.raises(
        ToolGatewayConflictError,
        match="exact same-root lifecycle authority",
    ):
        B03TaskRoutedToolVerifierPorts(
            store=store,
            lifecycle_reader=_LifecycleStoreBinding(store),
        )
    with pytest.raises(
        ToolGatewayConflictError,
        match="exact same-root lifecycle authority",
    ):
        B03TaskRoutedToolVerifierPorts(
            store=store,
            lifecycle_reader=LifecycleController(TaskExecutionStore(tmp_path)),
        )
    with pytest.raises(
        ToolGatewayConflictError,
        match="exact same-root lifecycle authority",
    ):
        B03TaskRoutedToolVerifierPorts(
            store=store,
            lifecycle_reader=LifecycleController(
                TaskExecutionStore(tmp_path / "foreign-store")
            ),
        )
    with pytest.raises(ValueError, match="requires the lifecycle reader"):
        compose_b09_b06_verifier_ports(store=store)
    with pytest.raises(
        ToolGatewayDormantError,
        match="single-ledger verifier composition is test-only",
    ):
        compose_b09_b06_verifier_ports(ledger=InMemoryToolAttemptLedger())

    calls = {}
    for execution_id in execution_ids:
        pair = pairs[execution_id]
        record = records[execution_id]
        assert record is not None
        assert record.reservation is not None
        assert record.dispatch is not None
        measurement = pair.measurement_binding
        reservation = SimpleNamespace(
            execution_id=execution_id,
            generation=1,
            subject_ref="shared-attempt-ref",
            reserved_by=record.invocation.owner,
            reservation_id=record.reservation.reservation_id,
            reservation_sha256=record.reservation.reservation_sha256,
        )
        dispatch = SimpleNamespace(
            dispatch_ref=record.dispatch.dispatch_ref,
            dispatch_sha256=record.dispatch.dispatch_sha256,
            effect_authorization_receipt_ref=record.dispatch.effect_receipt_ref,
        )
        view = lifecycle.read_lifecycle_view(execution_id)
        call = {
            "measurement_binding": measurement,
            "cumulative_usage": measurement.cumulative_usage,
            "usage_receipt_ref": measurement.provenance[0].source_receipt_ref,
            "responsibility_receipt_ref": measurement.responsibility_receipt_ref,
            "disposition": SettlementDisposition.EXECUTED_NO_EFFECT,
            "reservation": reservation,
            "dispatch": dispatch,
            "view": view,
        }
        calls[execution_id] = call
        dispatch_verification = router.verify_dispatch_binding(
            effect_receipt_ref=record.dispatch.effect_receipt_ref,
            reservation=reservation,
            view=view,
        )
        assert dispatch_verification is not None
        result = pair.projected_result.result
        observation = ProgressObservation(
            observation_id=f"observation-{execution_id}",
            execution_id=execution_id,
            generation=1,
            step_id=record.invocation.step_id,
            plan_item_id=record.invocation.plan_item_id,
            attempt_ref=record.invocation.attempt_ref,
            query_intent=record.invocation.descriptor_ref,
            normalized_query_cluster=record.invocation.descriptor_ref,
            source_digests=(),
            page_content_digests=(),
            evidence_coverage_refs=(),
            conflict_refs=(),
            unresolved_before=(),
            unresolved_after=(),
            verified_evidence_refs=result.artifacts,
            failure_class=ProgressFailureClass.EMPTY_RESULT,
            technical_success=True,
            executed=result.executed,
            outcome_known=result.outcome_known,
            duplicate_revision_reason=None,
            receipt_ref=result.receipt_ref,
            observed_at_unix_ms=NOW + 31,
            verified_by_controller=True,
        )
        progress_verification = router.verify_progress_observation(
            observation=observation,
            view=view,
        )
        assert progress_verification is not None
        verification = router.verify_usage_measurement(**call)
        assert verification is not None
        assert verification.execution_id == execution_id

        other_execution_id = next(
            item for item in execution_ids if item != execution_id
        )
        assert (
            router.verify_usage_measurement(
                measurement_binding=measurement,
                cumulative_usage=measurement.cumulative_usage,
                usage_receipt_ref=measurement.provenance[0].source_receipt_ref,
                responsibility_receipt_ref=(
                    measurement.responsibility_receipt_ref
                ),
                disposition=SettlementDisposition.EXECUTED_NO_EFFECT,
                reservation=reservation,
                dispatch=dispatch,
                view=lifecycle.read_lifecycle_view(other_execution_id),
            )
            is None
        )
        assert (
            router.verify_usage_measurement(
                **{**call, "view": SimpleNamespace(**view.model_dump())}
            )
            is None
        )
        duck_view = SimpleNamespace(**view.model_dump())
        assert (
            router.verify_dispatch_binding(
                effect_receipt_ref=record.dispatch.effect_receipt_ref,
                reservation=reservation,
                view=duck_view,
            )
            is None
        )
        assert (
            router.verify_progress_observation(
                observation=observation,
                view=duck_view,
            )
            is None
        )
        assert (
            router.verify_usage_measurement(
                **{
                    **call,
                    "view": view.model_copy(
                        update={"head_sequence": view.head_sequence - 1}
                    ),
                }
            )
            is None
        )
        assert (
            router.verify_usage_measurement(
                **{
                    **call,
                    "view": view.model_copy(update={"generation": 2}),
                }
            )
            is None
        )
        forged_phase = (
            TaskPhase.REVIEWING
            if view.task_execution.phase is not TaskPhase.REVIEWING
            else TaskPhase.EXECUTING
        )
        assert (
            router.verify_usage_measurement(
                **{
                    **call,
                    "view": view.model_copy(
                        update={
                            "task_execution": view.task_execution.model_copy(
                                update={"phase": forged_phase}
                            )
                        }
                    ),
                }
            )
            is None
        )

    raced_execution = execution_ids[0]
    raced_view = calls[raced_execution]["view"]
    original_read = B03DurableToolAttemptLedger.read_with_pairs
    advanced = False

    def advance_head_before_attempt_read(ledger, attempt_ref):
        nonlocal advanced
        if not advanced and ledger._execution_id == raced_execution:
            head = store.load_head(raced_execution)
            store.commit(
                raced_execution,
                (
                    LedgerEvent.create(
                        event_id="event-b09-router-head-advance",
                        event_type="test.b09_router_head_advance",
                        payload={"attempt_ref": attempt_ref},
                        task_execution_id=raced_execution,
                        agent_owner=raced_view.main_agent.identity.as_ref(),
                        occurred_at_unix_ms=NOW + 31,
                    ),
                ),
                expected_sequence=head.sequence,
                expected_generation=head.generation,
                idempotency_key="b09-router-head-advance",
                committed_at_unix_ms=NOW + 31,
            )
            advanced = True
        return original_read(ledger, attempt_ref)

    monkeypatch.setattr(
        B03DurableToolAttemptLedger,
        "read_with_pairs",
        advance_head_before_attempt_read,
    )
    assert router.verify_usage_measurement(**calls[raced_execution]) is None
    assert advanced


def test_package_adapter_preserves_digest_authority_and_correctable_cost() -> None:
    manifest = _manifest()
    descriptor = ToolPackageDescriptorAdapter().adapt(
        manifest,
        _package_binding(),
    )[0]
    receipt_ref = "stage1-host-receipt"
    host_result = ToolPackageV2HostResult(
        attempt_ref="stage1-attempt",
        result_ref="stage1-result",
        status="failed",
        disposition="validation_failed",
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        receipt_ref=receipt_ref,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=None,
        retryable=False,
        retry_after_unix_ms=None,
        result={"disposition": "validation_failed"},
        cumulative_usage=MeasuredBudgetVector.known_zero(tool_cost_units=4),
        measurement_provenance=(
            _provenance(
                attempt_ref="stage1-attempt",
                receipt_ref=receipt_ref,
                source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
                authority_ref="host:resource-index",
            ),
        ),
        error=ErrorEnvelope(
            code="validation_failed",
            message="the row did not pass validation",
            retryable=False,
            details={},
            cause_ref=None,
        ),
        completed_at_unix_ms=NOW,
    )
    state, disposition = map_package_business_disposition(host_result)
    assert state is ToolAttemptState.FAILED
    assert disposition is ToolExecutionDisposition.EXECUTED_NO_EFFECT
    assert host_result.cumulative_usage.tool_cost_units.value == 4
    assert descriptor.origin.package_digest == manifest.package_digest
    assert descriptor.origin.execution_authority_ref == "host:resource-index"

    legacy = object.__new__(HostToolPackageGateway)
    assert set(package_host_v2_protocol_gaps(legacy)) == {
        "query_tool_attempt",
        "execute_tool_attempt",
        "reconcile_tool_attempt",
    }
    with pytest.raises(ToolPackageHostDormantError):
        ToolPackageExecutionBackend(descriptor=descriptor, host=legacy)


@pytest.mark.parametrize(
    ("host_type", "method_name"),
    [
        (V2ToolPackageHost, "query_tool_attempt"),
        (V2ToolPackageHost, "execute_tool_attempt"),
        (V2ToolPackageHost, "reconcile_tool_attempt"),
        (ManagedMCPHost, "query_managed_tool"),
        (ManagedMCPHost, "execute_managed_tool"),
        (ManagedMCPHost, "reconcile_managed_tool"),
    ],
)
def test_managed_host_operations_require_request_bound_control(
    host_type: type,
    method_name: str,
) -> None:
    parameter = inspect.signature(
        getattr(host_type, method_name)
    ).parameters["control"]
    assert parameter.kind is inspect.Parameter.KEYWORD_ONLY
    assert parameter.default is inspect.Parameter.empty


class _RecordingManagedPhysicalBoundaryHost:
    def __init__(
        self,
        *,
        request: ToolBackendRequest,
        package_result: ToolPackageV2HostResult,
        mcp_outcome: ToolBackendOutcome,
    ) -> None:
        self.request = request
        self.package_result = package_result
        self.mcp_outcome = mcp_outcome
        self.controls: dict[str, list[ToolExecutionControl]] = {
            "query": [],
            "execute": [],
            "reconcile": [],
        }
        self.remaining_timeout_ms: dict[str, list[int]] = {
            "query": [],
            "execute": [],
            "reconcile": [],
        }
        self.execute_calls = 0

    def _record(
        self,
        operation: str,
        control: ToolExecutionControl,
    ) -> None:
        control.assert_request(self.request)
        self.controls[operation].append(control)
        self.remaining_timeout_ms[operation].append(
            control.remaining_timeout_ms()
        )

    def _assert_attempt(self, attempt_ref: str, idempotency_key: str) -> None:
        assert attempt_ref == self.request.attempt_ref
        assert idempotency_key == self.request.idempotency_key

    def query_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult:
        del package_id, package_version, package_digest, handler_ref
        self._assert_attempt(attempt_ref, idempotency_key)
        self._record("query", control)
        return self.package_result

    def execute_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        host_operation: str,
        attempt_ref: str,
        idempotency_key: str,
        effect_receipt_ref: str,
        arguments,
        timeout_ms: int,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult:
        del package_id, package_version, package_digest, handler_ref, host_operation
        self._assert_attempt(attempt_ref, idempotency_key)
        assert effect_receipt_ref == self.request.effect_receipt_ref
        assert dict(arguments) == self.request.arguments
        self._record("execute", control)
        assert timeout_ms == control.remaining_timeout_ms()
        self.execute_calls += 1
        return self.package_result

    def reconcile_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult:
        del package_id, package_version, package_digest, handler_ref
        self._assert_attempt(attempt_ref, idempotency_key)
        self._record("reconcile", control)
        return self.package_result

    def query_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome:
        del server_ref, configuration_sha256, managed_tool_ref
        self._assert_attempt(attempt_ref, idempotency_key)
        self._record("query", control)
        return self.mcp_outcome

    def execute_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        request: ToolBackendRequest,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome:
        del server_ref, configuration_sha256, managed_tool_ref
        assert request == self.request
        self._record("execute", control)
        self.execute_calls += 1
        return self.mcp_outcome

    def reconcile_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome:
        del server_ref, configuration_sha256, managed_tool_ref
        self._assert_attempt(attempt_ref, idempotency_key)
        self._record("reconcile", control)
        return self.mcp_outcome


@pytest.mark.parametrize("backend_kind", ("package", "mcp"))
def test_managed_package_and_mcp_physical_boundaries_share_request_control(
    backend_kind: str,
) -> None:
    if backend_kind == "package":
        descriptor = ToolPackageDescriptorAdapter().adapt(
            _manifest(),
            _package_binding(),
        )[0]
    else:
        descriptor = ManagedMCPDescriptorAdapter().adapt(_mcp_spec())
    attempt_ref = f"attempt-{backend_kind}-physical-control"
    request = ToolBackendRequest.create(
        execution_id=EXECUTION_ID,
        generation=1,
        step_id="step-managed-physical-control",
        attempt_ref=attempt_ref,
        call_ref=f"call-{backend_kind}-physical-control",
        descriptor_ref=descriptor.descriptor_ref,
        descriptor_sha256=descriptor.descriptor_sha256,
        arguments={"message": "physical boundary"},
        source_artifacts=(),
        idempotency_key=attempt_ref,
        effect_receipt_ref=f"effect-{backend_kind}-physical-control",
        effect_receipt_sha256="e" * 64,
        timeout_ms=descriptor.timeout_ms,
        deadline_unix_ms=NOW + descriptor.timeout_ms,
    )
    package_receipt_ref = f"package-receipt-{attempt_ref}"
    package_result = ToolPackageV2HostResult(
        attempt_ref=attempt_ref,
        result_ref=f"package-result-{attempt_ref}",
        status="succeeded",
        disposition="replayed",
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        receipt_ref=package_receipt_ref,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=None,
        retryable=False,
        retry_after_unix_ms=None,
        result={"status": "persisted"},
        cumulative_usage=MeasuredBudgetVector.known_zero(tool_cost_units=1),
        measurement_provenance=(
            _provenance(
                attempt_ref=attempt_ref,
                receipt_ref=package_receipt_ref,
                source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
                authority_ref=descriptor.origin.execution_authority_ref,
            ),
        ),
        error=None,
        completed_at_unix_ms=NOW,
    )
    mcp_outcome = _outcome(
        attempt_ref=attempt_ref,
        source_kind=MeasurementSourceKind.MCP_RECEIPT,
        authority_ref=descriptor.origin.execution_authority_ref,
    )
    host = _RecordingManagedPhysicalBoundaryHost(
        request=request,
        package_result=package_result,
        mcp_outcome=mcp_outcome,
    )
    backend = (
        ToolPackageExecutionBackend(descriptor=descriptor, host=host)
        if backend_kind == "package"
        else ManagedMCPExecutionBackend(descriptor=descriptor, host=host)
    )
    monotonic_ns = [2_000_000_000]
    context = DetachedToolExecutionContextFactory(
        wall_clock_high_water=DetachedToolWallClockHighWater(lambda: NOW),
        monotonic_ns=lambda: monotonic_ns[0],
    ).create(request)
    monotonic_ns[0] += 250_000_000
    expected_remaining = descriptor.timeout_ms - 250

    queried = backend.query(request, context=context)
    assert queried is not None
    assert queried.receipt_ref == (
        package_receipt_ref
        if backend_kind == "package"
        else mcp_outcome.receipt_ref
    )
    assert host.execute_calls == 0
    executed = backend.execute(request, context=context)
    reconciled = backend.reconcile(request, context=context)
    assert executed.receipt_ref == queried.receipt_ref
    assert reconciled is not None
    assert reconciled.receipt_ref == queried.receipt_ref
    assert host.execute_calls == 1

    active_controls = (
        host.controls["query"][0],
        host.controls["execute"][0],
        host.controls["reconcile"][0],
    )
    assert active_controls[0] == active_controls[1] == active_controls[2]
    assert all(
        control.cancellation is context.cancellation
        and control.remaining_timeout_ms() == expected_remaining
        for control in active_controls
    )
    assert host.remaining_timeout_ms["execute"] == [expected_remaining]

    expired_context = replace(
        context,
        deadline_monotonic_ns=monotonic_ns[0] - 1,
        cancellation=_FixedCancellationSignal(
            cancelled=True,
            reason_code="expired-managed-query",
        ),
    )
    expired_query = backend.query(request, context=expired_context)
    assert expired_query is not None
    assert expired_query.receipt_ref == queried.receipt_ref
    assert host.execute_calls == 1
    expired_control = host.controls["query"][1]
    expired_control.assert_request(request)
    assert expired_control.is_cancelled() is True
    assert expired_control.remaining_timeout_ms() == 1


def test_dormant_package_descriptor_cannot_enter_task_envelope() -> None:
    descriptor = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(available=False),
    )[0]
    registry = UnifiedToolRegistry(clock=lambda: NOW)
    registry.register_management_descriptor(descriptor)
    snapshot = registry.seal_management_registry()
    with pytest.raises(ToolEnvelopeViolation):
        registry.freeze_task_envelope(
            TaskToolEnvelopeRequest(
                created_by_controller=True,
                execution_id=EXECUTION_ID,
                generation=1,
                management_registry_sha256=snapshot.registry_sha256,
                allowed_tool_refs=(descriptor.descriptor_ref,),
                allowed_capability_refs=("resource_classification",),
                allowed_permission_refs=(),
                policy_ref="policy:task-tools",
                frozen_at_unix_ms=NOW,
            )
        )
