from __future__ import annotations

import hashlib
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    ToolAttemptReservationProfile,
)
from core.yichen_llm_workbench.v2.contracts import ArtifactRef
from core.yichen_llm_workbench.v2.management_catalog import (
    ManagedCatalogAuthority,
    ManagedMCPEntry,
    ManagedMCPToolDeclaration,
    ManagedToolPackageEntry,
    PutMCPMutation,
    PutSkillMutation,
    PutToolPackageMutation,
    ToolPackageProfileBinding,
    catalog_mutation_request_sha256,
)
from core.yichen_llm_workbench.v2.managed_package_declarations import (
    browser_service_managed_package_declaration,
)
from core.yichen_llm_workbench.v2.managed_runtime import (
    ManagedMCPRuntimeBinding,
    ManagedMCPRuntimeProfileBinding,
    ManagedMCPRuntimeRegistration,
    ManagedRuntimeMaterializer,
    ManagedRuntimeVerificationState,
    ToolPackageRuntimeBinding,
    ToolPackageRuntimeHandlerBinding,
    ToolPackageRuntimeRegistration,
)
from core.yichen_llm_workbench.v2.tools.descriptors import ToolAvailabilityState
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    CanonicalArtifactCommitReadback,
    GenericPackageArtifactAckReceipt,
    GenericPackageBinaryAttachment,
    GenericPackageHostError,
    GenericPackageTransportRequest,
    GenericPackageTransportResponse,
    GenericToolPackageHost,
    build_tool_package_runtime_registration,
)
from core.yichen_llm_workbench.v2.tools.mcp_adapter import (
    ManagedMCPDescriptorAdapter,
    ManagedMCPToolSpec,
)
from core.yichen_llm_workbench.v2.tools.package_adapter import (
    ToolPackageDescriptorAdapter,
    ToolPackageV2HostResult,
)
from core.yichen_llm_workbench.v2.tools.registry import (
    TaskToolEnvelopeRequest,
    UnifiedToolRegistry,
)
from tests.yichen_llm_workbench.test_tool_package import _manifest
from tests.yichen_llm_workbench.v2.test_unified_tools import _provenance
from core.yichen_llm_workbench.v2.measurements import (
    MeasuredBudgetVector,
    MeasurementSourceKind,
)


NOW = 1_777_200_000_000


def _apply(authority, mutation, *, command: str):
    snapshot = authority.load_snapshot()
    request_sha256 = catalog_mutation_request_sha256(
        expected_revision=snapshot.catalog_revision,
        mutation=mutation,
    )
    return authority.apply_mutation(
        mutation,
        expected_revision=snapshot.catalog_revision,
        command_ref=command,
        request_sha256=request_sha256,
        applied_at_unix_ms=NOW,
    )[0]


def _profile(descriptor, *, profile_ref: str):
    return ToolAttemptReservationProfile.create(
        profile_ref=profile_ref,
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


def _package_binding(
    manifest,
    *,
    artifact_commit_ack: bool = True,
) -> ToolPackageRuntimeBinding:
    return ToolPackageRuntimeBinding.create(
        binding_ref="test.package.host.binding.v1",
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        host_authority_ref="host:test.package.v2",
        permission_authority_ref="permission:test.package",
        permission_refs=(),
        authorization_policy_ref="policy:test.package",
        sandbox_policy_ref="sandbox:test.package",
        network_policy_ref="network:test.package",
        credential_authority_ref=None,
        managed_asset_refs=("asset:test.package.manifest",),
        handler_bindings=tuple(
            sorted(
                (
                    ToolPackageRuntimeHandlerBinding(
                        handler_ref=tool.handler_ref,
                        host_operation=tool.host_operation,
                    )
                    for tool in manifest.tools
                ),
                key=lambda item: item.handler_ref,
            )
        ),
        v2_attempt_protocol=True,
        request_bound_control=True,
        stable_idempotency=True,
        measured_usage=True,
        measurement_provenance=True,
        canonical_binary_ingest=True,
        artifact_commit_ack=artifact_commit_ack,
        caller_identity_binding=True,
        checked_at_unix_ms=NOW,
    )


class _PackageHost:
    def __init__(self, binding: ToolPackageRuntimeBinding) -> None:
        self.binding = binding
        self.describe_calls = 0

    def describe_tool_package_runtime(self, **_kwargs):
        self.describe_calls += 1
        return self.binding

    def query_tool_attempt(self, **_kwargs):
        raise AssertionError("materialization must not query a Tool Attempt")

    def execute_tool_attempt(self, **_kwargs):
        raise AssertionError("materialization must not execute a Tool Attempt")

    def reconcile_tool_attempt(self, **_kwargs):
        raise AssertionError("materialization must not reconcile a Tool Attempt")


def _package_setup(
    *,
    executable: bool = True,
    verification_state: ManagedRuntimeVerificationState = (
        ManagedRuntimeVerificationState.VERIFIED
    ),
):
    manifest = _manifest()
    binding = _package_binding(manifest, artifact_commit_ack=executable)
    descriptors = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    profiles = tuple(
        _profile(
            descriptor,
            profile_ref=(
                f"budget.test.package.{descriptor.origin.package_handler_ref}.v1"
            ),
        )
        for descriptor in descriptors
    )
    profiles_by_ref = {item.descriptor_ref: item for item in profiles}
    entry = ManagedToolPackageEntry(
        entry_ref="tool-package.test.runtime.v1",
        desired_enabled=True,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        binding_ref=binding.binding_ref,
        binding_sha256=binding.binding_sha256,
        profile_bindings=tuple(
            sorted(
                (
                    ToolPackageProfileBinding(
                        handler_ref=descriptor.origin.package_handler_ref,
                        profile_ref=profiles_by_ref[
                            descriptor.descriptor_ref
                        ].profile_ref,
                        profile_sha256=profiles_by_ref[
                            descriptor.descriptor_ref
                        ].profile_sha256,
                    )
                    for descriptor in descriptors
                ),
                key=lambda item: item.handler_ref,
            )
        ),
    )
    host = _PackageHost(binding)
    registration = ToolPackageRuntimeRegistration(
        entry_ref=entry.entry_ref,
        manifest=manifest,
        profiles=profiles,
        host=host,
        verification_state=verification_state,
    )
    return entry, registration, host


def test_available_test_package_materializes_one_exact_bundle_and_envelope(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    entry, registration, host = _package_setup()
    _apply(
        authority,
        PutToolPackageMutation(entry=entry),
        command="control.catalog.test.package.available",
    )

    result = ManagedRuntimeMaterializer(
        tool_package_registrations=(registration,),
    ).materialize(catalog_authority=authority)

    projection = result.snapshot.entries[0]
    assert host.describe_calls == 1
    assert projection.runtime_state is ToolAvailabilityState.AVAILABLE
    assert (
        projection.verification_state
        is ManagedRuntimeVerificationState.VERIFIED
    )
    assert projection.descriptor_refs == result.snapshot.task_authorizable_descriptor_refs
    assert tuple(item.descriptor_ref for item in result.bundle.descriptors) == (
        projection.descriptor_refs
    )
    assert tuple(
        item.descriptor_ref for item in result.bundle.attempt_reservation_profiles
    ) == projection.descriptor_refs
    assert set(result.bundle.backends) == set(projection.descriptor_refs)

    registry = UnifiedToolRegistry(clock=lambda: NOW)
    for descriptor in result.bundle.descriptors:
        registry.register_management_descriptor(descriptor)
    snapshot = registry.seal_management_registry()
    descriptor = result.bundle.descriptors[0]
    envelope = registry.freeze_task_envelope(
        TaskToolEnvelopeRequest(
            created_by_controller=True,
            execution_id="task-managed-runtime-1",
            generation=1,
            management_registry_sha256=snapshot.registry_sha256,
            allowed_tool_refs=(descriptor.descriptor_ref,),
            allowed_capability_refs=descriptor.required_capability_refs,
            allowed_permission_refs=descriptor.security.permission_refs,
            policy_ref="policy:test.managed-runtime",
            frozen_at_unix_ms=NOW,
        )
    )
    assert envelope.descriptor_refs == (descriptor.descriptor_ref,)


def test_package_without_artifact_ack_is_dormant_and_has_no_runtime_backend(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    entry, registration, _host = _package_setup(executable=False)
    _apply(
        authority,
        PutToolPackageMutation(entry=entry),
        command="control.catalog.test.package.no-ack",
    )

    result = ManagedRuntimeMaterializer(
        tool_package_registrations=(registration,),
    ).materialize(catalog_authority=authority)

    projection = result.snapshot.entries[0]
    assert projection.runtime_state is ToolAvailabilityState.DORMANT
    assert projection.verification_state is ManagedRuntimeVerificationState.FAILED
    assert projection.reason_code == "tool_package_runtime_handshake_incomplete"
    assert projection.task_authorizable_descriptor_refs == ()
    assert result.bundle.descriptors == ()
    assert dict(result.bundle.backends) == {}


def test_desired_disabled_does_not_probe_a_registered_host(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    entry, registration, host = _package_setup()
    disabled = entry.model_copy(update={"desired_enabled": False})
    _apply(
        authority,
        PutToolPackageMutation(entry=disabled),
        command="control.catalog.test.package.disabled",
    )

    result = ManagedRuntimeMaterializer(
        tool_package_registrations=(registration,),
    ).materialize(catalog_authority=authority)

    assert host.describe_calls == 0
    assert result.snapshot.entries[0].desired_enabled is False
    assert (
        result.snapshot.entries[0].verification_state
        is ManagedRuntimeVerificationState.NOT_APPLICABLE
    )
    assert result.snapshot.entries[0].reason_code == "managed_catalog_desired_disabled"
    assert result.snapshot.task_authorizable_descriptor_refs == ()


def test_browser_service_fails_closed_without_a_transport_registration(
    tmp_path,
):
    declaration = browser_service_managed_package_declaration(Path.cwd())
    entry = declaration.mutation.entry
    assert len(declaration.profiles) == 16
    assert declaration.binding.executable
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    _apply(
        authority,
        PutToolPackageMutation(entry=entry),
        command="control.catalog.browser.service.v2.no-registration",
    )

    result = ManagedRuntimeMaterializer().materialize(catalog_authority=authority)

    projection = result.snapshot.entries[0]
    assert projection.runtime_state is ToolAvailabilityState.DORMANT
    assert (
        projection.verification_state
        is ManagedRuntimeVerificationState.UNTESTED
    )
    assert projection.reason_code == "tool_package_runtime_registration_absent"
    assert result.snapshot.task_authorizable_descriptor_refs == ()
    assert result.bundle.attempt_reservation_profiles == ()


def test_legacy_skill_remains_readable_but_never_materialized(
    tmp_path,
    monkeypatch,
):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    _apply(
        authority,
        PutSkillMutation(
            entry_ref="skill.test.runtime",
            desired_enabled=True,
            skill_ref="test.runtime",
            display_name="Runtime skill",
            description="A managed Skill runtime asset.",
            content_utf8="# Runtime skill\n\nUse frozen task tools only.\n",
        ),
        command="control.catalog.test.skill",
    )
    original = authority.load_skill_content
    calls: list[str] = []

    def load(entry_ref: str) -> str:
        calls.append(entry_ref)
        return original(entry_ref)

    monkeypatch.setattr(authority, "load_skill_content", load)
    result = ManagedRuntimeMaterializer().materialize(catalog_authority=authority)

    assert not calls
    assert result.snapshot.entries[0].runtime_state is ToolAvailabilityState.DORMANT
    assert (
        result.snapshot.entries[0].verification_state
        is ManagedRuntimeVerificationState.NOT_APPLICABLE
    )
    assert result.snapshot.entries[0].reason_code == 'managed_catalog_shared_sequence_required'
    assert result.snapshot.task_authorizable_descriptor_refs == ()
    assert not result.skill_assets
    assert authority.load_skill_content('skill.test.runtime').startswith('# Runtime skill')
    assert calls == ['skill.test.runtime']


class _MCPHost:
    def __init__(self, binding: ManagedMCPRuntimeBinding) -> None:
        self.binding = binding

    def describe_managed_mcp_runtime(self, **_kwargs):
        return self.binding

    def query_managed_tool(self, **_kwargs):
        raise AssertionError("materialization must not query MCP")

    def execute_managed_tool(self, **_kwargs):
        raise AssertionError("materialization must not execute MCP")

    def reconcile_managed_tool(self, **_kwargs):
        raise AssertionError("materialization must not reconcile MCP")


def test_available_test_mcp_reuses_managed_adapter_and_exact_profile(tmp_path):
    configuration_sha256 = "7" * 64
    declaration = ManagedMCPToolDeclaration(
        managed_tool_ref="test.lookup",
        display_name="Test lookup",
        description="Read one test record.",
        input_schema={"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]},
        output_schema={"type": "object", "properties": {"items": {"type": "array", "items": {"type": "string"}}}},
        timeout_ms=4_000,
        required_capability_refs=(),
    )
    descriptor = ManagedMCPDescriptorAdapter().adapt(
        ManagedMCPToolSpec.create(
            server_ref="mcp-server.test",
            server_configuration_sha256=configuration_sha256,
            managed_tool_ref=declaration.managed_tool_ref,
            display_name=declaration.display_name,
            description=declaration.description,
            input_schema=declaration.input_schema,
            output_schema=declaration.output_schema,
            execution_authority_ref="host:test.mcp.v2",
            permission_authority_ref="permission:test.mcp",
            permission_refs=(),
            authorization_policy_ref="policy:test.mcp",
            sandbox_policy_ref="sandbox:test.mcp",
            network_policy_ref="network:test.mcp",
            credential_authority_ref="credential.test.mcp",
            managed_asset_refs=("asset:test.mcp.config",),
            required_capability_refs=(),
            timeout_ms=declaration.timeout_ms,
            healthy=True,
            checked_at_unix_ms=NOW,
        )
    )
    profile = _profile(descriptor, profile_ref="budget.test.mcp.lookup.v1")
    binding = ManagedMCPRuntimeBinding.create(
        server_ref="mcp-server.test",
        managed_connection_ref="mcp-connection.test",
        credential_ref="credential.test.mcp",
        configuration_ref="mcp-config.test",
        execution_authority_ref="host:test.mcp.v2",
        permission_authority_ref="permission:test.mcp",
        permission_refs=(),
        authorization_policy_ref="policy:test.mcp",
        sandbox_policy_ref="sandbox:test.mcp",
        network_policy_ref="network:test.mcp",
        managed_asset_refs=("asset:test.mcp.config",),
        profile_bindings=(
            ManagedMCPRuntimeProfileBinding(
                managed_tool_ref=declaration.managed_tool_ref,
                profile_ref=profile.profile_ref,
                profile_sha256=profile.profile_sha256,
            ),
        ),
        v2_attempt_protocol=True,
        request_bound_control=True,
        stable_idempotency=True,
        measured_usage=True,
        measurement_provenance=True,
        caller_identity_binding=True,
        checked_at_unix_ms=NOW,
        configuration_sha256=configuration_sha256,
    )
    entry = ManagedMCPEntry(
        entry_ref="mcp.test.runtime",
        desired_enabled=True,
        server_ref=binding.server_ref,
        managed_connection_ref=binding.managed_connection_ref,
        credential_ref=binding.credential_ref,
        configuration_ref=binding.configuration_ref,
        configuration_sha256=configuration_sha256,
        tools=(declaration,),
    )
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    _apply(
        authority,
        PutMCPMutation(entry=entry),
        command="control.catalog.test.mcp.available",
    )
    legacy_fixture = ManagedRuntimeMaterializer(
        mcp_registrations=(
            ManagedMCPRuntimeRegistration(
                entry_ref=entry.entry_ref,
                profiles=(profile,),
                host=_MCPHost(binding),
                verification_state=ManagedRuntimeVerificationState.VERIFIED,
            ),
        ),
    )
    result = legacy_fixture.materialize(catalog_authority=authority)
    assert result.snapshot.entries[0].runtime_state is ToolAvailabilityState.DORMANT
    assert result.snapshot.entries[0].reason_code == 'managed_catalog_shared_sequence_required'
    assert not result.bundle.descriptors
    # Historical independent-host fixture regression, not a production route.
    bundle = legacy_fixture.materialize_interactive_mcp(declarations=(entry,))
    assert bundle.descriptors[0].origin.mcp_server_ref == entry.server_ref
    assert bundle.attempt_reservation_profiles == (profile,)


class _NeverCancelled:
    reason_code = None

    def is_set(self) -> bool:
        return False

    def checkpoint_deadline(self) -> None:
        return None


class _CancellationSignal:
    def __init__(self) -> None:
        self.reason_code: str | None = None
        self._set = False

    def is_set(self) -> bool:
        return self._set

    def checkpoint_deadline(self) -> None:
        return None

    def cancel(self) -> None:
        self._set = True
        self.reason_code = "test.cancelled_during_transport"


def _control(
    *,
    attempt_ref: str,
    cancellation: _NeverCancelled | _CancellationSignal | None = None,
) -> ToolExecutionControl:
    return ToolExecutionControl(
        execution_id="task-generic-package-1",
        generation=1,
        step_id="step-generic-package-1",
        attempt_ref=attempt_ref,
        request_sha256="9" * 64,
        deadline_monotonic_ns=10_000_000_000,
        cancellation=cancellation or _NeverCancelled(),
        _monotonic_ns=lambda: 1,
    )


def _package_result(
    *,
    attempt_ref: str,
    authority_ref: str,
    artifact_bytes: int = 0,
):
    receipt_ref = f"receipt-{attempt_ref}"
    return ToolPackageV2HostResult(
        attempt_ref=attempt_ref,
        result_ref=f"result-{attempt_ref}",
        status="succeeded",
        disposition="applied",
        executed=True,
        effect=True,
        effect_ref=f"effect-{attempt_ref}",
        outcome_known=True,
        receipt_ref=receipt_ref,
        responsibility_receipt_ref=None,
        measurement_responsibility_receipt_ref=None,
        retryable=False,
        retry_after_unix_ms=None,
        result={"status": "ok"},
        cumulative_usage=MeasuredBudgetVector.known_zero(
            artifact_bytes=artifact_bytes,
        ),
        measurement_provenance=(
            _provenance(
                attempt_ref=attempt_ref,
                receipt_ref=receipt_ref,
                source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
                authority_ref=authority_ref,
            ),
        ),
        error=None,
        completed_at_unix_ms=NOW,
    )


class _ArtifactIngestor:
    def __init__(self, events: list[str], *, wrong_attempt: bool = False) -> None:
        self.events = events
        self.wrong_attempt = wrong_attempt

    def commit_and_readback(self, *, attempt_ref, attachment, **_kwargs):
        self.events.append("commit_readback")
        bound_attempt = "attempt-other" if self.wrong_attempt else attempt_ref
        return CanonicalArtifactCommitReadback.create(
            attempt_ref=bound_attempt,
            attachment_ref=attachment.attachment_ref,
            source_sha256=attachment.sha256,
            source_media_type=attachment.media_type,
            source_size_bytes=len(attachment.data),
            artifact=ArtifactRef(
                artifact_ref=f"artifact-{attachment.attachment_ref}",
                sha256=attachment.sha256,
                media_type=attachment.media_type,
                size_bytes=len(attachment.data),
            ),
            commit_receipt_ref=f"commit-{attachment.attachment_ref}",
            committed=True,
            read_back_verified=True,
        )


class _Transport:
    def __init__(
        self,
        *,
        response: GenericPackageTransportResponse | None,
        events: list[str],
        wrong_ack: bool = False,
        cancel_on_invoke: _CancellationSignal | None = None,
        operation_responses: dict[str, GenericPackageTransportResponse | None]
        | None = None,
    ) -> None:
        self.response = response
        self.events = events
        self.wrong_ack = wrong_ack
        self.cancel_on_invoke = cancel_on_invoke
        self.operation_responses = dict(operation_responses or {})
        self.requests = []
        self.acks = []

    def invoke(self, request, *, control):
        assert control.attempt_ref == request.attempt_ref
        self.events.append("invoke")
        self.requests.append(request)
        if self.cancel_on_invoke is not None:
            self.cancel_on_invoke.cancel()
        return self.operation_responses.get(request.operation, self.response)

    def acknowledge_artifacts(self, ack, *, control):
        assert control.attempt_ref == ack.attempt_ref
        self.events.append("ack")
        self.acks.append(ack)
        return GenericPackageArtifactAckReceipt.create(
            ack_sha256=("f" * 64 if self.wrong_ack else ack.ack_sha256),
            attempt_ref=ack.attempt_ref,
            receipt_ref=f"ack-receipt-{ack.attempt_ref}",
            acknowledged=True,
        )


def test_generic_registration_factory_can_be_available_while_untested(tmp_path):
    entry, frozen_registration, frozen_host = _package_setup()
    events: list[str] = []
    transport = _Transport(
        response=GenericPackageTransportResponse(
            result=_package_result(
                attempt_ref="attempt-generic-registration",
                authority_ref=frozen_host.binding.host_authority_ref,
            )
        ),
        events=events,
    )
    registration = build_tool_package_runtime_registration(
        entry_ref=entry.entry_ref,
        manifest=frozen_registration.manifest,
        binding=frozen_host.binding,
        profiles=frozen_registration.profiles,
        transport=transport,
        artifact_ingestor=_ArtifactIngestor(events),
        verification_state=ManagedRuntimeVerificationState.UNTESTED,
    )
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    _apply(
        authority,
        PutToolPackageMutation(entry=entry),
        command="control.catalog.test.package.available-untested",
    )

    result = ManagedRuntimeMaterializer(
        tool_package_registrations=(registration,),
    ).materialize(catalog_authority=authority)

    projection = result.snapshot.entries[0]
    assert projection.runtime_state is ToolAvailabilityState.AVAILABLE
    assert (
        projection.verification_state
        is ManagedRuntimeVerificationState.UNTESTED
    )
    assert projection.reason_code is None
    assert registration.host.describe_tool_package_runtime(
        package_id=entry.package_id,
        package_version=entry.package_version,
        package_digest=entry.package_digest,
    ).binding_sha256 == entry.binding_sha256
    assert events == []


def _generic_host_fixture(*, wrong_attempt=False, wrong_ack=False):
    manifest = _manifest()
    binding = _package_binding(manifest)
    attempt_ref = "attempt-generic-package-1"
    payload = b"canonical package attachment"
    attachment = GenericPackageBinaryAttachment(
        attachment_ref="attachment-1",
        media_type="application/octet-stream",
        sha256=hashlib.sha256(payload).hexdigest(),
        data=payload,
    )
    response = GenericPackageTransportResponse(
        result=_package_result(
            attempt_ref=attempt_ref,
            authority_ref=binding.host_authority_ref,
            artifact_bytes=len(payload),
        ),
        attachments=(attachment,),
    )
    events: list[str] = []
    transport = _Transport(response=response, events=events, wrong_ack=wrong_ack)
    ingestor = _ArtifactIngestor(events, wrong_attempt=wrong_attempt)
    host = GenericToolPackageHost(
        manifest=manifest,
        binding=binding,
        transport=transport,
        artifact_ingestor=ingestor,
    )
    return host, manifest, binding, transport, events, attempt_ref


def test_generic_package_host_commits_readback_before_exact_transport_ack():
    host, manifest, binding, transport, events, attempt_ref = (
        _generic_host_fixture()
    )
    tool = manifest.tools[0]
    result = host.execute_tool_attempt(
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        handler_ref=tool.handler_ref,
        host_operation=tool.host_operation,
        attempt_ref=attempt_ref,
        idempotency_key="generic-package-idempotency-1",
        effect_receipt_ref="effect-receipt-generic-package-1",
        arguments={"base_revision": 1, "action": {}},
        timeout_ms=tool.timeout_ms,
        control=_control(attempt_ref=attempt_ref),
    )

    assert result.attempt_ref == attempt_ref
    assert result.result["workbench_canonical_artifacts"][0]["artifact"][
        "sha256"
    ] == transport.response.attachments[0].sha256
    assert events == ["invoke", "commit_readback", "ack"]
    assert transport.acks[0].commits[0].artifact.sha256 == (
        transport.response.attachments[0].sha256
    )
    assert host.describe_tool_package_runtime(
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
    ) == binding


@pytest.mark.parametrize("failure_stage", ("commit", "prepare_ack", "transport_ack", "accept_ack", "unclassified"))
def test_generic_controller_attachment_failure_logs_only_fixed_site_and_error_kind(
    failure_stage, caplog, monkeypatch,
):
    from dataclasses import replace

    from core.yichen_llm_workbench.v2.tool_artifacts import _ControllerAttachmentDeliveryError
    from core.yichen_llm_workbench.v2.tools.generic_package_host import (
        ControllerCanonicalToolArtifactIngestor,
    )

    host, manifest, _binding, transport, events, attempt_ref = _generic_host_fixture()
    ingestor = host._artifact_ingestor
    host._artifact_ingestor = ControllerCanonicalToolArtifactIngestor()
    error = (
        type("private-error-class", (RuntimeError,), {})("private-message")
        if failure_stage == "unclassified" else RuntimeError("private-message")
    )

    class CommitPort:
        def commit_batch_and_readback(self, *, attachments, **values):
            if failure_stage == "commit":
                raise error
            return tuple(ingestor.commit_and_readback(attachment=item, **values) for item in attachments)

        def prepare_ack(self, *, ack, **_values):
            if failure_stage == "prepare_ack":
                raise error
            return ack, None

        def accept_ack(self, **_values):
            raise error

    original_ack = transport.acknowledge_artifacts

    def acknowledge(ack, *, control):
        if failure_stage in {"transport_ack", "unclassified"}:
            raise error
        return original_ack(ack, control=control)

    monkeypatch.setattr(transport, "acknowledge_artifacts", acknowledge)
    tool = manifest.tools[0]
    control = replace(_control(attempt_ref=attempt_ref), _artifact_commit=CommitPort())
    with pytest.raises(_ControllerAttachmentDeliveryError) as raised:
        host.execute_tool_attempt(
            package_id=manifest.package_id, package_version=manifest.package_version,
            package_digest=manifest.package_digest, handler_ref=tool.handler_ref,
            host_operation=tool.host_operation, attempt_ref=attempt_ref,
            idempotency_key="private-idempotency", effect_receipt_ref="private-effect",
            arguments={"base_revision": 1, "action": {}}, timeout_ms=tool.timeout_ms,
            control=control,
        )
    assert raised.value.__cause__ is error
    [record] = caplog.records
    request_digest, failure_line, error_kind = record.args
    assert request_digest == transport.requests[0].request_sha256
    assert type(failure_line) is int and failure_line > 0
    assert error_kind == ("unclassified" if failure_stage == "unclassified" else "RuntimeError")
    assert "stage=accept_response" in caplog.text
    assert "private-" not in caplog.text
    assert attempt_ref not in caplog.text
    assert events.count("invoke") == 1


def test_generic_package_host_never_acks_a_mismatched_readback_proof():
    host, manifest, _binding, transport, events, attempt_ref = (
        _generic_host_fixture(wrong_attempt=True)
    )
    tool = manifest.tools[0]
    with pytest.raises(GenericPackageHostError, match="not committed"):
        host.execute_tool_attempt(
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            handler_ref=tool.handler_ref,
            host_operation=tool.host_operation,
            attempt_ref=attempt_ref,
            idempotency_key="generic-package-idempotency-2",
            effect_receipt_ref="effect-receipt-generic-package-2",
            arguments={"base_revision": 1, "action": {}},
            timeout_ms=tool.timeout_ms,
            control=_control(attempt_ref=attempt_ref),
        )
    assert events == ["invoke", "commit_readback"]
    assert transport.acks == []


def test_generic_package_host_rejects_an_ack_for_another_commit():
    host, manifest, _binding, _transport, events, attempt_ref = (
        _generic_host_fixture(wrong_ack=True)
    )
    tool = manifest.tools[0]
    with pytest.raises(GenericPackageHostError, match="ACK is not exact"):
        host.execute_tool_attempt(
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            handler_ref=tool.handler_ref,
            host_operation=tool.host_operation,
            attempt_ref=attempt_ref,
            idempotency_key="generic-package-idempotency-3",
            effect_receipt_ref="effect-receipt-generic-package-3",
            arguments={"base_revision": 1, "action": {}},
            timeout_ms=tool.timeout_ms,
            control=_control(attempt_ref=attempt_ref),
        )
    assert events == ["invoke", "commit_readback", "ack"]


def test_generic_package_host_keeps_exact_known_result_when_cancelled_during_transport():
    host, manifest, binding, transport, events, attempt_ref = (
        _generic_host_fixture()
    )
    cancellation = _CancellationSignal()
    transport.cancel_on_invoke = cancellation
    tool = manifest.tools[0]

    result = host.execute_tool_attempt(
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        handler_ref=tool.handler_ref,
        host_operation=tool.host_operation,
        attempt_ref=attempt_ref,
        idempotency_key="generic-package-idempotency-cancel-race",
        effect_receipt_ref="effect-receipt-generic-package-cancel-race",
        arguments={"base_revision": 1, "action": {}},
        timeout_ms=tool.timeout_ms,
        control=_control(attempt_ref=attempt_ref, cancellation=cancellation),
    )

    assert cancellation.is_set() is True
    assert result.attempt_ref == attempt_ref
    assert result.status == "succeeded"
    assert result.disposition == "applied"
    assert result.executed is True
    assert result.effect is True
    assert result.outcome_known is True
    assert result.result_ref == f"result-{attempt_ref}"
    assert events == ["invoke", "commit_readback", "ack"]
    assert transport.acks[0].transport_request_sha256 == (
        transport.requests[0].request_sha256
    )
    assert transport.acks[0].commits[0].attempt_ref == attempt_ref
    assert host.describe_tool_package_runtime(
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
    ) == binding


@pytest.mark.parametrize(
    ("failure", "recovery_operation", "error_match", "expected_events"),
    (
        (
            "ack_mismatch",
            "query",
            "ACK is not exact",
            ("invoke", "commit_readback", "ack", "invoke", "commit_readback", "ack"),
        ),
        (
            "commit_proof_mismatch",
            "reconcile",
            "not committed",
            ("invoke", "commit_readback", "invoke", "commit_readback", "ack"),
        ),
        (
            "execute_no_response",
            "query",
            "no result",
            ("invoke", "invoke", "commit_readback", "ack"),
        ),
    ),
)
def test_generic_package_host_recovery_does_not_fabricate_cancelled_no_effect(
    failure,
    recovery_operation,
    error_match,
    expected_events,
):
    host, manifest, _binding, transport, events, attempt_ref = _generic_host_fixture(
        wrong_attempt=failure == "commit_proof_mismatch",
        wrong_ack=failure == "ack_mismatch",
    )
    cancellation = _CancellationSignal()
    transport.cancel_on_invoke = cancellation
    known_response = transport.response
    assert known_response is not None
    transport.operation_responses[recovery_operation] = known_response
    if failure == "execute_no_response":
        transport.operation_responses["execute"] = None
    tool = manifest.tools[0]

    with pytest.raises(GenericPackageHostError, match=error_match):
        host.execute_tool_attempt(
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            handler_ref=tool.handler_ref,
            host_operation=tool.host_operation,
            attempt_ref=attempt_ref,
            idempotency_key="generic-package-idempotency-recovery",
            effect_receipt_ref="effect-receipt-generic-package-recovery",
            arguments={"base_revision": 1, "action": {}},
            timeout_ms=tool.timeout_ms,
            control=_control(attempt_ref=attempt_ref, cancellation=cancellation),
        )

    assert cancellation.is_set() is True
    transport.wrong_ack = False
    host._artifact_ingestor.wrong_attempt = False
    recovery_control = _control(attempt_ref=attempt_ref, cancellation=cancellation)
    if recovery_operation == "query":
        recovered = host.query_tool_attempt(
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            handler_ref=tool.handler_ref,
            attempt_ref=attempt_ref,
            idempotency_key="generic-package-idempotency-recovery",
            control=recovery_control,
        )
    else:
        recovered = host.reconcile_tool_attempt(
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            handler_ref=tool.handler_ref,
            attempt_ref=attempt_ref,
            idempotency_key="generic-package-idempotency-recovery",
            control=recovery_control,
        )

    assert recovered is not None
    assert recovered.status == "succeeded"
    assert recovered.disposition == "applied"
    assert recovered.executed is True
    assert recovered.effect is True
    assert recovered.outcome_known is True
    assert recovered.receipt_ref == known_response.result.receipt_ref
    assert recovered.cumulative_usage == known_response.result.cumulative_usage
    assert recovered.result["status"] == "ok"
    assert recovered.result["workbench_canonical_artifacts"][0]["artifact"][
        "sha256"
    ] == known_response.attachments[0].sha256
    assert events == list(expected_events)


@pytest.mark.parametrize("field", ("script", "profile_path", "api_key"))
def test_generic_transport_envelope_rejects_host_authority_fields(field):
    values = {
        "operation": "query",
        "package_id": "test.package",
        "package_version": 1,
        "package_digest": "a" * 64,
        "handler_ref": "test.handler",
        "host_operation": "llm.workbench.tool_packages.call",
        "attempt_ref": "attempt-generic-package-fields",
        "idempotency_key": "generic-package-fields",
        "effect_receipt_ref": None,
        "arguments": {},
        "execution_id": "task-generic-package-fields",
        "generation": 1,
        "step_id": "step-generic-package-fields",
        "controller_request_sha256": "b" * 64,
        "timeout_ms": 1_000,
        field: "forbidden",
    }
    with pytest.raises(GenericPackageHostError, match="unknown transport fields"):
        GenericPackageTransportRequest.create(**values)
