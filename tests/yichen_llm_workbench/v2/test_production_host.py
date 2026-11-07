from __future__ import annotations

import hashlib
import json
import subprocess
import sys
import time
from dataclasses import replace
from shutil import copy2
from pathlib import Path

import pytest

import core.yichen_llm_workbench.v2.production_config as production_config_module
import core.yichen_llm_workbench.v2.production_host as production_host_module
import core.yichen_llm_workbench.v2.runtime_instances as runtime_instances_module
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.contracts import WebSearchBackend
from core.yichen_llm_workbench.ocr import WorkbenchOcrError, WorkbenchOcrRegistry
from core.yichen_llm_workbench.tool_package import tool_package_digest
from core.yichen_llm_workbench.v2.contracts import (
    OwnerRef,
    TaskOriginEnvelope,
    TaskOriginKind,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    ToolAttemptReservationProfile,
)
from core.yichen_llm_workbench.v2.config import (
    RoleModelDefaults,
    atomic_write_json,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from core.yichen_llm_workbench.v2.provider_management import (
    ProviderCatalogApplyRequest,
    ProviderCatalogAuthority,
    ProviderCatalogSetEnabledMutation,
    provider_catalog_request_sha256,
    provider_model_option_ref,
)
from core.yichen_llm_workbench.v2.kernel import KernelDormantError
from core.yichen_llm_workbench.v2.main_agent import (
    ModelSafeContextProjection,
    ModelSafeRegisteredProjection,
)
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    MANAGED_PROVIDER_RESPONSE_SCHEMA_REF,
    managed_provider_response_schema_sha256,
)
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    PROVIDER_OBSERVATION_DIMENSIONS,
)
from core.yichen_llm_workbench.v2.management_catalog import (
    ManagedCatalogAuthority,
    PutSkillMutation,
    catalog_mutation_request_sha256,
)
from core.yichen_llm_workbench.v2.production_host import (
    ProductionHostError,
    ProductionHostPhase,
    ProductionHostStartupError,
    prepare_workbench_v2_production_host,
)
from core.yichen_llm_workbench.v2.production_config import (
    ManagedNonWebToolBundle,
    ProductionConfigError,
)
from core.yichen_llm_workbench.v2.runtime_instances import (
    begin_clean_runtime_instance,
)
from core.yichen_llm_workbench.v2.tools.ocr_adapter import (
    ManagedOcrProductionOwner,
    PP_OCR_DESCRIPTOR_REF,
    build_managed_ocr_tool_components,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_CATALOG_READ_AUTHORITY,
    ControlDisclosureClass,
    ControlTaskScope,
    StandardControlCallerGrant,
    StandardControlCatalogResponse,
    StandardTaskCallerGrant,
    StandardTaskListResponse,
)
from core.yichen_llm_workbench.v2.standard_task_refs import public_task_ref
from core.yichen_llm_workbench.v2.tools.package_adapter import (
    ToolPackageDescriptorAdapter,
    ToolPackageExecutionBackend,
)
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.descriptors import ToolAvailabilityState
from core.yichen_llm_workbench.v2.tools.child_coordination import CHILD_COORDINATION_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.task_runtime_provider import CurrentTaskProviderAdapter
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor,
    GenericPackageBinaryAttachment,
    GenericPackageTransportResponse,
    GenericToolPackageHost,
)
from core.yichen_llm_workbench.v2.tool_artifacts import (
    GenericPackageArtifactAckReceipt,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
)
from core.yichen_llm_workbench.v2.web_management import (
    WebManagementAuthority,
    WebManagementAvailability,
    WebPolicySettings,
)
from tests.yichen_llm_workbench.test_tool_package import _manifest
from tests.yichen_llm_workbench.v2.test_managed_runtime import (
    _package_binding as _runtime_package_binding,
    _package_result,
)
from tests.yichen_llm_workbench.v2.test_unified_tools import _package_binding
from tests.yichen_llm_workbench.v2.test_ocr_tool_adapter import _policy, _probe


class _ManagedPackageHost:
    def query_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("production composition must not query a package host")

    def execute_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("production composition must not execute a package host")

    def reconcile_tool_attempt(self, *, control: ToolExecutionControl, **_kwargs):
        assert isinstance(control, ToolExecutionControl)
        raise AssertionError("production composition must not reconcile a package host")


def _package_attempt_profile(descriptor) -> ToolAttemptReservationProfile:
    return ToolAttemptReservationProfile.create(
        profile_ref=f"budget-profile:{descriptor.descriptor_ref}.test.v1",
        descriptor_ref=descriptor.descriptor_ref,
        descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref,
        rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref,
        timeout_ms=descriptor.timeout_ms,
        reservation=BudgetLimitVector.from_overrides(
            wall_time_ms=descriptor.timeout_ms,
            active_time_ms=descriptor.timeout_ms,
            tool_cost_units=4,
            artifact_bytes=1_048_576,
            model_projection_bytes=1_048_576,
            ui_projection_bytes=1_048_576,
            step_working_set_bytes=1_048_576,
            database_write_bytes=1_048_576,
        ),
    )

class _ManagedPackageAuthority:
    def __init__(self, descriptor, backend) -> None:
        self.authority_ref = descriptor.origin.execution_authority_ref
        self._descriptor = descriptor
        self._backend = backend

    def verify_backend_identity(self, *, descriptor, backend) -> bool:
        return descriptor == self._descriptor and backend is self._backend


_PRODUCTION_ATTACHMENT_BYTES = b"\x89PNG\r\n\x1a\nproduction-attachment"


class _ProductionAttachmentTransport:
    def __init__(self, *, authority_ref: str) -> None:
        self._authority_ref = authority_ref
        self._responses = {}

    def invoke(self, request, *, control):
        assert control.execution_id == request.execution_id
        assert control.generation == request.generation
        assert control.step_id == request.step_id
        assert control.attempt_ref == request.attempt_ref
        assert control.request_sha256 == request.controller_request_sha256
        response = self._responses.get(request.attempt_ref)
        if request.operation != "execute" or response is not None:
            return response
        control.raise_if_cancelled()
        attachment = GenericPackageBinaryAttachment(
            attachment_ref="attachment:production-lifecycle",
            media_type="image/png",
            sha256=hashlib.sha256(_PRODUCTION_ATTACHMENT_BYTES).hexdigest(),
            data=_PRODUCTION_ATTACHMENT_BYTES,
        )
        result = _package_result(
            attempt_ref=request.attempt_ref,
            authority_ref=self._authority_ref,
            artifact_bytes=len(_PRODUCTION_ATTACHMENT_BYTES),
        ).model_copy(
            update={
                "effect": False,
                "effect_ref": None,
                "result": {
                    "attachment_ref": attachment.attachment_ref,
                    "media_type": attachment.media_type,
                    "sha256": attachment.sha256,
                    "size_bytes": len(attachment.data),
                },
            }
        )
        response = GenericPackageTransportResponse(
            result=result,
            attachments=(attachment,),
        )
        self._responses[request.attempt_ref] = response
        return response

    def acknowledge_artifacts(self, ack, *, control):
        assert control.attempt_ref == ack.attempt_ref
        response = self._responses[ack.attempt_ref]
        [attachment] = response.attachments
        [commit] = ack.commits
        assert commit.attachment_ref == attachment.attachment_ref
        assert commit.source_sha256 == attachment.sha256
        assert commit.source_media_type == attachment.media_type
        assert commit.source_size_bytes == len(attachment.data)
        return GenericPackageArtifactAckReceipt.create(
            ack_sha256=ack.ack_sha256,
            attempt_ref=ack.attempt_ref,
            receipt_ref=f"ack-receipt-{ack.attempt_ref}",
            acknowledged=True,
        )


def _production_attachment_bundle():
    base_manifest = _manifest()
    [base_tool] = base_manifest.tools
    unsigned_manifest = base_manifest.model_copy(
        update={
            "package_digest": "0" * 64,
            "tools": [base_tool.model_copy(update={"timeout_ms": 120_000})],
        }
    )
    manifest = unsigned_manifest.model_copy(
        update={"package_digest": tool_package_digest(unsigned_manifest)}
    )
    binding = _runtime_package_binding(manifest)
    [descriptor] = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    transport = _ProductionAttachmentTransport(
        authority_ref=binding.host_authority_ref,
    )
    package_host = GenericToolPackageHost(
        manifest=manifest,
        binding=binding,
        transport=transport,
        artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
    )
    backend = ToolPackageExecutionBackend(
        descriptor=descriptor,
        host=package_host,
    )
    authority = _ManagedPackageAuthority(descriptor, backend)
    return (
        ManagedNonWebToolBundle(
            descriptors=(descriptor,),
            attempt_reservation_profiles=(_package_attempt_profile(descriptor),),
            backends={descriptor.descriptor_ref: backend},
            backend_identity_authorities={authority.authority_ref: authority},
        ),
        descriptor.descriptor_ref,
        transport,
    )


def _grants():
    owner = OwnerRef(
        owner_namespace="person/workbench",
        owner_id="production-host-test-owner",
    )
    origin = TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=owner,
        caller_ref="caller:production-host-test",
        authenticated=True,
        authentication_context_ref="auth:production-host-test",
        beichen_consultation_allowed=False,
    )
    return (
        StandardTaskCallerGrant(
            origin=origin,
            allowed_task_port_refs=("port:production-host-test",),
        ),
        StandardControlCallerGrant(
            owner=owner,
            caller_ref="caller:production-host-control-test",
            authentication_context_ref="auth:production-host-control-test",
            authenticated=True,
            disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
            task_scope=ControlTaskScope.OWNER,
            authority_refs=(CONTROL_CATALOG_READ_AUTHORITY,),
        ),
    )


def _synthetic_available_ocr_owner(
    roots: WorkbenchRoots,
) -> ManagedOcrProductionOwner:
    """Build the frozen available PP-OCR owner without preparing or dispatching it."""

    credential_root = roots.data_root / "v2_control" / "ocr_model_credentials"
    registry = WorkbenchOcrRegistry(
        roots.resource_root,
        ocr_runtime_root=roots.ocr_runtime_root,
        model_asset_root=roots.model_asset_root,
        credential_root=credential_root,
    )
    components = build_managed_ocr_tool_components(
        registry=registry,
        pp_policy=_policy(),
        checked_at_unix_ms=10,
        prepare_pp=False,
        _frozen_pp_probe=_probe(),
    )
    return ManagedOcrProductionOwner(
        roots=roots,
        credential_root=credential_root,
        registry=registry,
        components=components,
    )


def test_production_assembly_materializes_all_enabled_v2_external_routes(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    data_root = tmp_path / "managed-external-data"
    config_root = data_root / "config"
    config_root.mkdir(parents=True)
    packaged = repository_root / "core/yichen_llm_workbench/config"
    copy2(packaged / "runtime.json", config_root / "runtime.json")
    copy2(packaged / "search.json", config_root / "search.json")
    secret = "unit-only-external-secret"
    atomic_write_json(config_root / "channels.json", {
        "schema_version": "1.0",
        "channels": [{
            "channel_id": "external_chat",
            "provider_id": "external_chat",
            "adapter": "openai",
            "channel_role": "chat",
            "system_managed": False,
            "enabled": True,
            "native_web_search_enabled": False,
            "base_url": "https://example.invalid/v1",
            "auth_kind": "bearer",
            "max_concurrent": 1,
            "headers": {},
            "models": [{
                "model_id": "external_model",
                "provider_model": "external-model",
                "operations": ["chat"],
                "capabilities": ["structured_output", "tool_calling"],
                "default_parameters": {},
            }],
            "options": {"api_variant": "openai_chat_completions"},
        }, {
            "channel_id": "external_backup",
            "provider_id": "external_backup",
            "adapter": "openai",
            "channel_role": "chat",
            "system_managed": False,
            "enabled": True,
            "native_web_search_enabled": False,
            "base_url": "https://backup.example.invalid/v1",
            "auth_kind": "bearer",
            "max_concurrent": 1,
            "headers": {},
            "models": [{
                "model_id": "backup_model",
                "provider_model": "backup-model",
                "operations": ["chat"],
                "capabilities": ["structured_output", "tool_calling"],
                "default_parameters": {},
            }],
            "options": {"api_variant": "openai_chat_completions"},
        }],
    })
    atomic_write_json(config_root / "settings.json", {
        "schema_version": "1.0",
        "default_chat_route": {
            "channel_id": "external_chat",
            "model_id": "external_model",
        },
        "default_tool_call_limit": 64,
        "execution_policy": {},
        "base_prompt": "Complete the supplied task.",
    })
    projection = CredentialStore(data_root / "v2_control").set_channel_secret(
        "external_chat",
        secret,
    )
    backup_projection = CredentialStore(data_root / "v2_control").set_channel_secret(
        "external_backup",
        "unit-only-backup-secret",
    )

    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(str(data_root), str(repository_root)),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_003,
    )
    try:
        assembly = host._assembly
        physical_by_id = {
            item.channel_id: item
            for item in assembly.provider_runtime_plan.channels_config.channels
        }
        registrations_by_id = {
            item.private_route_binding.channel_id: item
            for item in assembly.provider_routes
        }
        assert set(physical_by_id) == {"external_chat", "external_backup"}
        assert physical_by_id["external_chat"].api_key == secret
        assert physical_by_id["external_backup"].api_key == "unit-only-backup-secret"
        registration = registrations_by_id["external_chat"]
        backup_registration = registrations_by_id["external_backup"]
        assert registration.private_route_binding.credential_ref == (
            projection.credential_ref
        )
        assert registration.private_route_binding.credential_generation == (
            projection.generation
        )
        assert registration.route.credential_ref == projection.credential_ref
        assert backup_registration.private_route_binding.credential_ref == (
            backup_projection.credential_ref
        )
        assert {
            option.model_option_ref
            for option in assembly.control_plane_plan.model_options.options
        } == {
            registration.route.model_option_ref,
            backup_registration.route.model_option_ref,
        }
        assert assembly.provider_catalog_snapshot.catalog_revision == 1
        assert secret not in (config_root / "channels.json").read_text(
            encoding="utf-8"
        )
    finally:
        host.stop()
        host.retire()

    control_root = data_root / "v2_control"
    backup_ref = provider_model_option_ref("external_backup", "backup_model")
    settings_store = WorkbenchV2SettingsStore(control_root)
    current_settings = settings_store.load()
    settings_store.apply_patch(
        {
            "default_main_model_ref": backup_ref,
            "role_default_model_refs": RoleModelDefaults(
                chat=backup_ref
            ).model_dump(mode="json"),
            "allowed_child_model_refs": (backup_ref,),
        },
        expected_revision=current_settings.revision,
    )
    authority = ProviderCatalogAuthority(control_root)
    disable_legacy_default = ProviderCatalogApplyRequest(
        operation="llm.management.providers.apply",
        caller_idempotency_key="disable-legacy-bootstrap-route",
        expected_revision=1,
        mutation=ProviderCatalogSetEnabledMutation(
            channel_id="external_chat",
            enabled=False,
        ),
    )
    authority.apply_mutation(
        disable_legacy_default,
        command_ref="provider-command:" + "f" * 64,
        request_sha256=provider_catalog_request_sha256(disable_legacy_default),
        applied_at_unix_ms=1_777_000_000_004,
    )

    rebuilt = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(str(data_root), str(repository_root)),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_005,
    )
    try:
        assert {
            option.model_option_ref
            for option in rebuilt._assembly.control_plane_plan.model_options.options
        } == {backup_ref}
        assert WorkbenchV2SettingsStore(control_root).load().default_main_model_ref == (
            backup_ref
        )
        assert rebuilt._assembly.provider_catalog_snapshot.catalog_revision == 2
    finally:
        rebuilt.stop()
        rebuilt.retire()


def test_production_non_web_bundle_is_sealed_and_scoped_by_task_port(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    task_grant = task_grant.model_copy(
        update={
            "allowed_task_port_refs": (
                "port:production-host-empty",
                "port:production-host-no-web",
                "port:production-host-tools",
            )
        }
    )
    descriptor = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(),
    )[0]
    backend = ToolPackageExecutionBackend(
        descriptor=descriptor,
        host=_ManagedPackageHost(),
    )
    authority = _ManagedPackageAuthority(descriptor, backend)
    bundle = ManagedNonWebToolBundle(
        descriptors=(descriptor,),
        attempt_reservation_profiles=(_package_attempt_profile(descriptor),),
        backends={descriptor.descriptor_ref: backend},
        backend_identity_authorities={authority.authority_ref: authority},
    )
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "managed-tools-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        managed_non_web_tools=bundle,
        task_port_non_web_tool_refs={
            "port:production-host-tools": (descriptor.descriptor_ref,),
        },
        task_port_web_enabled={"port:production-host-no-web": False},
        checked_at_unix_ms=1_777_000_000_000,
    )
    try:
        assembly = host._assembly
        registered = {
            item.descriptor_ref
            for item in assembly.composition.tool_registry.management_snapshot.descriptors
        }
        assert descriptor.descriptor_ref in registered
        assert assembly.tool_backends[descriptor.descriptor_ref] is backend
        assert (
            assembly.tool_backend_identity_authorities[authority.authority_ref]
            is authority
        )
        tool_route = assembly.composition.route_registry._routes[
            "port:production-host-tools"
        ]
        empty_route = assembly.composition.route_registry._routes[
            "port:production-host-empty"
        ]
        no_web_route = assembly.composition.route_registry._routes[
            "port:production-host-no-web"
        ]
        web_refs = tuple(
            sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF))
        )
        assert tool_route.capability.allowed_tool_refs == tuple(
            sorted((*web_refs, CHILD_COORDINATION_DESCRIPTOR_REF, descriptor.descriptor_ref))
        )
        assert tool_route.capability.disclosed_tool_refs == ()
        assert empty_route.capability.allowed_tool_refs == tuple(sorted((*web_refs, CHILD_COORDINATION_DESCRIPTOR_REF)))
        assert empty_route.capability.disclosed_tool_refs == ()
        assert no_web_route.capability.allowed_tool_refs == (CHILD_COORDINATION_DESCRIPTOR_REF,)
        assert no_web_route.capability.disclosed_tool_refs == ()
        assert (
            assembly.composition.policy_registry.resolve(
                "port:production-host-tools"
            ).tool_policy_sha256
            != assembly.composition.policy_registry.resolve(
                "port:production-host-empty"
            ).tool_policy_sha256
        )
    finally:
        host.stop()
        host.retire()


def test_production_host_can_omit_managed_web_tools(tmp_path: Path) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "no-web-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        expose_managed_web_tools=False,
        checked_at_unix_ms=1_777_000_000_000,
    )
    try:
        assembly = host._assembly
        registered = {
            item.descriptor_ref
            for item in assembly.composition.tool_registry.management_snapshot.descriptors
        }
        assert {
            WEB_OPEN_DESCRIPTOR_REF,
            WEB_SEARCH_DESCRIPTOR_REF,
        } <= registered
        route = assembly.composition.route_registry._routes[
            "port:production-host-test"
        ]
        assert route.capability.allowed_tool_refs == (CHILD_COORDINATION_DESCRIPTOR_REF,)
        assert route.capability.disclosed_tool_refs == ()
    finally:
        host.stop()
        host.retire()


def test_production_rebuild_keeps_missing_key_web_pair_dormant(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "dormant-web-data"),
        str(repository_root),
    )
    first = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    first.stop()
    first.retire()

    snapshot = WebManagementAuthority(
        roots.data_root / production_config_module.V2_CONTROL_DIRECTORY
    ).replace_policy(WebPolicySettings(backend=WebSearchBackend.DEEPSEEK_API))
    assert snapshot.availability is WebManagementAvailability.DORMANT

    rebuilt = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_001,
    )
    try:
        assembly = rebuilt._assembly
        web_descriptors = tuple(
            item
            for item in assembly.composition.tool_registry.management_snapshot.descriptors
            if item.descriptor_ref
            in {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF}
        )
        assert len(web_descriptors) == 2
        assert all(
            item.health.state is ToolAvailabilityState.DORMANT
            and item.health.reason_code
            == "llm.workbench.v2.web.required_credential_missing"
            for item in web_descriptors
        )
        route = assembly.composition.route_registry._routes[
            "port:production-host-test"
        ]
        assert not {
            WEB_OPEN_DESCRIPTOR_REF,
            WEB_SEARCH_DESCRIPTOR_REF,
        } & set(route.capability.allowed_tool_refs)
        assert route.capability.disclosed_tool_refs == ()
        assert assembly.web_runtime_plan.management_snapshot_sha256 == (
            snapshot.snapshot_sha256
        )
        assert assembly.web_runtime_plan.credential_generation == 0
        assert assembly.web_runtime_plan.availability is ToolAvailabilityState.DORMANT
    finally:
        rebuilt.stop()
        rebuilt.retire()


def test_fresh_legacy_missing_key_freezes_dormant_before_strict_runtime_parse(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "fresh-missing-key-data"),
        str(repository_root),
    )
    packaged = repository_root / "core" / "yichen_llm_workbench" / "config"
    legacy = roots.data_root / "config"
    legacy.mkdir(parents=True)
    for filename in ("runtime.json", "channels.json", "settings.json", "search.json"):
        copy2(packaged / filename, legacy / filename)
    search_path = legacy / "search.json"
    search_payload = json.loads(search_path.read_text(encoding="utf-8"))
    search_payload.update({"backend": "deepseek_api", "api_key": ""})
    search_path.write_text(
        json.dumps(search_payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    host = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_002,
    )
    try:
        assembly = host._assembly
        assert (
            assembly.web_management_snapshot.availability
            is WebManagementAvailability.DORMANT
        )
        assert assembly.web_runtime_plan.availability is ToolAvailabilityState.DORMANT
        route = assembly.composition.route_registry._routes[
            "port:production-host-test"
        ]
        assert not {
            WEB_OPEN_DESCRIPTOR_REF,
            WEB_SEARCH_DESCRIPTOR_REF,
        } & set(route.capability.allowed_tool_refs)
    finally:
        host.stop()
        host.retire()


def test_production_package_without_v2_host_stays_dormant(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    descriptor = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(available=False),
    )[0]
    bundle = ManagedNonWebToolBundle(
        descriptors=(descriptor,),
        attempt_reservation_profiles=(_package_attempt_profile(descriptor),),
        backends={},
        backend_identity_authorities={},
    )
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "dormant-package-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        managed_non_web_tools=bundle,
        checked_at_unix_ms=1_777_000_000_000,
    )
    try:
        route = host._assembly.composition.route_registry._routes[
            "port:production-host-test"
        ]
        assert route.capability.allowed_tool_refs == tuple(
            sorted((WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF, CHILD_COORDINATION_DESCRIPTOR_REF))
        )
        assert route.capability.disclosed_tool_refs == ()
        assert descriptor in (
            host._assembly.composition.tool_registry.management_snapshot.descriptors
        )
    finally:
        host.stop()
        host.retire()

    with pytest.raises(ProductionConfigError, match="dormant descriptor"):
        prepare_workbench_v2_production_host(
            roots=WorkbenchRoots.resolve(
                str(tmp_path / "dormant-selection-data"),
                str(repository_root),
            ),
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            managed_non_web_tools=bundle,
            task_port_non_web_tool_refs={
                "port:production-host-test": (descriptor.descriptor_ref,),
            },
            checked_at_unix_ms=1_777_000_000_000,
        )

    available = ToolPackageDescriptorAdapter().adapt(
        _manifest(),
        _package_binding(),
    )[0]
    with pytest.raises(ProductionConfigError, match="does not exactly match"):
        ManagedNonWebToolBundle(
            descriptors=(available,),
            attempt_reservation_profiles=(_package_attempt_profile(available),),
            backends={},
            backend_identity_authorities={},
        )


def test_shipping_host_publishes_only_standard_ports_after_startup_handoff(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    assert host.phase is ProductionHostPhase.PREPARED

    class Resolver:
        def resolve(self, _request):
            raise AssertionError("empty production test must not resolve an input")

    host.bind_managed_input_resolver(Resolver())
    context_policy = host._assembly.composition.policy_registry.resolve(
        "port:production-host-test"
    )
    assert context_policy.output_schema_ref == MANAGED_PROVIDER_RESPONSE_SCHEMA_REF
    assert (
        context_policy.output_schema_sha256
        == managed_provider_response_schema_sha256()
    )
    assert context_policy.registered_projection_schema_sha256 == canonical_sha256(
        ModelSafeRegisteredProjection.model_json_schema()
    )
    assert context_policy.context_projection_schema_sha256 == canonical_sha256(
        ModelSafeContextProjection.model_json_schema()
    )
    assert (
        context_policy.output_schema_sha256
        != context_policy.registered_projection_schema_sha256
    )
    budget_policy = host._assembly.composition.budget_policy
    step_reservation = budget_policy.maximum_step_attempt_reservation
    assert set(BudgetLimitVector.model_fields) == set(FRAMEWORK_BUDGET_DIMENSIONS)
    assert not set(PROVIDER_OBSERVATION_DIMENSIONS) & set(BudgetLimitVector.model_fields)
    assert step_reservation == BudgetLimitVector.from_overrides(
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
    assert budget_policy.fuse_on_unknown_dimensions == ()
    with pytest.raises(ProductionHostError, match="not published"):
        host.published_ports

    published = host.start()
    task_port = published.task_port("terminal")
    control_port = published.control_port("owner")
    try:
        assert host.phase is ProductionHostPhase.RUNNING
        assert host.reconfiguration_live_task_count() == 0
        assert host.runtime_provider_catalog_identity() == (
            host._assembly.provider_catalog_snapshot.catalog_revision,
            host._assembly.provider_catalog_snapshot.catalog_sha256,
        )
        with pytest.raises(ProductionHostError, match="frozen after startup"):
            host.bind_managed_input_resolver(Resolver())
        host.release_managed_inputs("execution:no-managed-inputs")
        assert published.startup_state == "handoff_complete"
        assert published.task_names == ("terminal",)
        assert published.control_names == ("owner",)
        assert not hasattr(published, "application_port")
        task_result = task_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "limit": 10,
            }
        )
        control_result = control_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.control.catalog",
            }
        )
        assert type(task_result) is StandardTaskListResponse
        assert task_result.tasks == ()
        assert type(control_result) is StandardControlCatalogResponse
    finally:
        host.stop()

    assert host.phase is ProductionHostPhase.STOPPED
    with pytest.raises(KernelDormantError, match="not accepting application operations"):
        task_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "limit": 10,
            }
        )


def test_real_production_host_starts_empty_after_discarding_old_runtime(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    data_root = tmp_path / "clean-start-data"
    corrupt_task = data_root / "v2_kernel" / "task_state_v2" / "corrupt"
    corrupt_task.mkdir(parents=True)
    (corrupt_task / "task.json").write_bytes(b"{")
    completed = data_root / "v2_kernel" / "final_ledger" / "old-final.json"
    completed.parent.mkdir(parents=True)
    completed.write_bytes(b"old-final")
    control_sentinel = data_root / "v2_control" / "clean-start-sentinel"
    control_sentinel.parent.mkdir(parents=True)
    control_sentinel.write_bytes(b"control")
    ocr_sentinel = data_root / "ocr_state" / "clean-start-sentinel"
    ocr_sentinel.parent.mkdir(parents=True)
    ocr_sentinel.write_bytes(b"ocr")
    roots = replace(
        WorkbenchRoots.resolve(str(data_root), str(repository_root)),
        runtime_instance_ref="runtime:real-host-clean-start",
    )

    monotonic_value = 0.0

    def slow_cleanup_clock() -> float:
        nonlocal monotonic_value
        monotonic_value += 1.0
        return monotonic_value

    with monkeypatch.context() as cleanup_patch:
        cleanup_patch.setattr(
            runtime_instances_module,
            "_monotonic_seconds",
            slow_cleanup_clock,
        )
        host = prepare_workbench_v2_production_host(
            roots=roots,
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            expose_managed_web_tools=False,
            checked_at_unix_ms=1_777_000_000_000,
        )
        published = host.start()
        try:
            task_port = published.task_port("terminal")
            result = task_port.call(
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.list",
                    "limit": 10,
                }
            )
            assert type(result) is StandardTaskListResponse
            assert result.tasks == ()
            old_ref = public_task_ref(
                origin=task_grant.origin,
                task_port_ref="port:production-host-test",
                execution_id="old-execution-from-prior-runtime",
            )
            missing = task_port.call(
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.get",
                    "execution_ref": old_ref,
                }
            )
            assert missing.error is not None
            assert missing.error.code == "task_not_found"
            assert missing.error.retryable is False
            assert not corrupt_task.exists()
            assert not completed.exists()
            assert control_sentinel.read_bytes() == b"control"
            assert ocr_sentinel.read_bytes() == b"ocr"
            marker = json.loads(
                (data_root / "v2_runtime_instance.json").read_text(
                    encoding="utf-8"
                )
            )
            assert marker["discard_cleanup_complete"] is False
            assert marker["discard_cleanup_error_kind"] == (
                "CleanupBudgetExceeded"
            )
        finally:
            host.stop()
            host.retire()

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:real-host-clean-start",
    )
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_running_host_rejects_unbootstrappable_persisted_settings_preflight(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "rebuild-preflight-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    host.start()
    try:
        control_root = host._assembly.control_plane_plan.config_dir
        settings_store = WorkbenchV2SettingsStore(control_root)
        settings = settings_store.load()
        assert host.preflight_persisted_rebuild() == settings.revision

        poisoned, receipt = settings_store.apply_patch(
            {"default_main_model_ref": None},
            expected_revision=settings.revision,
        )
        assert receipt.changed
        assert poisoned.default_main_model_ref is None
        with pytest.raises(
            ProductionHostError,
            match="persisted production settings cannot rebuild",
        ):
            host.preflight_persisted_rebuild()
        assert host.phase is ProductionHostPhase.RUNNING
    finally:
        host.stop()


def test_terminal_retire_releases_same_roots_and_dormants_every_old_port(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(str(tmp_path / "data"), str(repository_root))

    first = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    published = first.start()
    task_port = published.task_port("terminal")
    control_port = published.control_port("owner")
    application = first._application
    assert application is not None
    first.stop()
    first.retire()
    assert first.phase is ProductionHostPhase.RETIRED

    with pytest.raises(KernelDormantError, match="dormant"):
        task_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "limit": 10,
            }
        )
    with pytest.raises(KernelDormantError, match="dormant"):
        control_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.control.catalog",
            }
        )
    with pytest.raises(KernelDormantError, match="dormant"):
        _ = application.system_release_ready

    replacement = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    replacement.start()
    replacement.stop()
    replacement.retire()
    assert replacement.phase is ProductionHostPhase.RETIRED


def test_available_pp_ocr_host_stop_retire_rebuilds_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The production lifecycle must close a frozen available OCR owner exactly once."""

    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "available-ocr-production-data"),
        str(repository_root),
    )
    prepared: list[ManagedOcrProductionOwner] = []

    def prepare_available_owner(
        cls,
        *,
        roots: WorkbenchRoots,
        credential_root: Path,
        pp_policy,
        checked_at_unix_ms: int,
        wall_clock_ms=None,
        monotonic_ns=None,
    ) -> ManagedOcrProductionOwner:
        del cls, credential_root, pp_policy, checked_at_unix_ms
        del wall_clock_ms, monotonic_ns
        owner = _synthetic_available_ocr_owner(roots)
        prepared.append(owner)
        return owner

    monkeypatch.setattr(
        production_config_module.ManagedOcrProductionOwner,
        "prepare",
        classmethod(prepare_available_owner),
    )

    host = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    owner = host._assembly.ocr_runtime_owner
    assert prepared == [owner]
    pp_descriptor = next(
        descriptor
        for descriptor in owner.components.descriptors
        if descriptor.descriptor_ref == PP_OCR_DESCRIPTOR_REF
    )
    assert pp_descriptor.health.state is ToolAvailabilityState.AVAILABLE
    assert owner.components.pp_asset_snapshot is not None
    assert PP_OCR_DESCRIPTOR_REF in owner.components.backends
    assert owner.registry.active_worker_count == 0
    assert owner.registry._credentials.preparer_thread_active is False

    replacement = None
    try:
        host.start()
        assert host.phase is ProductionHostPhase.RUNNING
        assert owner.opened is True

        host.stop()
        assert host.phase is ProductionHostPhase.STOPPED
        assert owner.closed is True
        assert owner.opened is False
        assert owner.registry.active_worker_count == 0
        assert owner.registry._credentials.preparer_thread_active is False

        host.retire()
        assert host.phase is ProductionHostPhase.RETIRED
        assert host.terminal_zero_active is True

        replacement = prepare_workbench_v2_production_host(
            roots=roots,
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            checked_at_unix_ms=1_777_000_000_001,
        )
        replacement.start()
        replacement.stop()
        replacement.retire()
        assert replacement.phase is ProductionHostPhase.RETIRED
        assert replacement.terminal_zero_active is True
        replacement_owner = replacement._assembly.ocr_runtime_owner
        assert replacement_owner.closed is True
        assert replacement_owner.registry.active_worker_count == 0
        assert replacement_owner.registry._credentials.preparer_thread_active is False
    finally:
        if replacement is not None and replacement.phase in {
            ProductionHostPhase.RUNNING,
            ProductionHostPhase.STOPPING,
        }:
            replacement.stop()
        if replacement is not None and replacement.phase is ProductionHostPhase.STOPPED:
            replacement.retire()
        if host.phase in {
            ProductionHostPhase.RUNNING,
            ProductionHostPhase.STOPPING,
        }:
            host.stop()
        if host.phase is ProductionHostPhase.STOPPED:
            host.retire()


def test_ocr_chat_forward_rejects_nonvision_default_before_provider_request(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "ocr-no-vision-data"),
        str(repository_root),
    )
    host = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    try:
        host.start()
        runtime = host._assembly.provider_runtime_host._runtime
        assert runtime._jobs == {}
        with pytest.raises(WorkbenchOcrError) as failure:
            host.resolve_ocr_chat_route({})
        assert failure.value.code == "llm.workbench.v2.vision_model_unavailable"
        assert runtime._jobs == {}
    finally:
        if host.phase is ProductionHostPhase.RUNNING:
            host.stop()
        if host.phase is ProductionHostPhase.STOPPED:
            host.retire()


def test_direct_production_host_cannot_prepare_while_same_root_is_owned(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(str(tmp_path / "owned-data"), str(repository_root))
    first = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    with pytest.raises(
        ProductionHostError,
        match="already owned or unavailable",
    ):
        prepare_workbench_v2_production_host(
            roots=roots,
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            checked_at_unix_ms=1_777_000_000_000,
        )

    first.stop()
    first.retire()
    replacement = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_001,
    )
    replacement.stop()
    replacement.retire()


def test_production_root_authority_is_cross_process_and_released_on_exit(
    tmp_path: Path,
) -> None:
    root = tmp_path / "cross-process-root"
    ready = tmp_path / "root-owner-ready"
    script = "\n".join(
        (
            "import os, sys",
            "from pathlib import Path",
            "from core.yichen_llm_workbench.v2.production_host import "
            "_WorkbenchV2ProductionRootAuthority",
            "owner = _WorkbenchV2ProductionRootAuthority.acquire(Path(sys.argv[1]))",
            "Path(sys.argv[2]).write_text('held', encoding='ascii')",
            "sys.stdin.readline()",
            "os._exit(17)",
        )
    )
    process = subprocess.Popen(
        [sys.executable, "-c", script, str(root), str(ready)],
        cwd=Path(__file__).resolve().parents[3],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        deadline = time.monotonic() + 10
        while not ready.exists() and process.poll() is None:
            if time.monotonic() >= deadline:
                pytest.fail("root authority subprocess did not become ready")
            time.sleep(0.02)
        if not ready.exists():
            stdout, stderr = process.communicate(timeout=5)
            pytest.fail(f"root authority subprocess exited early: {stdout}{stderr}")
        with pytest.raises(ProductionHostError, match="already owned or unavailable"):
            production_host_module._WorkbenchV2ProductionRootAuthority.acquire(root)
        process.communicate(input="exit\n", timeout=5)
        assert process.returncode == 17
        replacement = (
            production_host_module._WorkbenchV2ProductionRootAuthority.acquire(root)
        )
        replacement.close()
    finally:
        if process.poll() is None:
            process.terminate()
        process.communicate(timeout=5)


def test_host_stop_retries_same_kernel_without_closing_ocr_owner(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "retryable-stop-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    published = host.start()
    application = host._application
    assert application is not None
    original_verify = production_host_module.WorkbenchV2ApplicationPort.stop
    fail_once = True

    def fail_first_preflight(candidate) -> None:
        nonlocal fail_once
        if fail_once:
            fail_once = False
            raise OSError("synthetic host stop boundary failure")
        original_verify(candidate)

    monkeypatch.setattr(
        production_host_module.WorkbenchV2ApplicationPort,
        "stop",
        fail_first_preflight,
    )

    try:
        with pytest.raises(OSError, match="stop boundary failure"):
            host.stop()

        assert host.phase is ProductionHostPhase.RUNNING
        assert application.lifecycle_phase == "active"
        assert host._published is published
        assert host._assembly.ocr_runtime_owner.closed is False
        assert host.terminal_zero_active is False

        host.stop()
        assert host.phase is ProductionHostPhase.STOPPED
        assert application.lifecycle_phase == "stopped"
        assert host._published is None
        assert host._assembly.ocr_runtime_owner.closed is True
        host.retire()
        assert host.phase is ProductionHostPhase.RETIRED
        assert host.terminal_zero_active is True
    finally:
        if host.phase in {
            ProductionHostPhase.RUNNING,
            ProductionHostPhase.STOPPING,
        }:
            host.stop()
        if host.phase is ProductionHostPhase.STOPPED:
            host.retire()


def test_host_stop_poisoned_kernel_closes_ocr_and_stays_failed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "poisoned-stop-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    host.start()
    application = host._application
    assert application is not None
    original_close = CurrentTaskProviderAdapter.stop
    lose_confirmation_once = True

    def close_then_lose_confirmation(candidate, **kwargs) -> None:
        nonlocal lose_confirmation_once
        original_close(candidate, **kwargs)
        if lose_confirmation_once:
            lose_confirmation_once = False
            raise OSError("synthetic provider stop release confirmation loss")

    monkeypatch.setattr(
        CurrentTaskProviderAdapter,
        "stop",
        close_then_lose_confirmation,
    )

    with pytest.raises(OSError, match="release confirmation loss"):
        host.stop()

    assert application.lifecycle_phase == "failed"
    assert host.phase is ProductionHostPhase.FAILED
    assert host._published is not None
    assert host._assembly.ocr_runtime_owner.closed is True
    assert host.terminal_zero_active is False
    with pytest.raises(ProductionHostError, match="terminal phase"):
        host.stop()


def test_startup_publication_failure_retains_active_kernel_for_same_host_retry(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "retryable-startup-cleanup-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    provider = host._assembly.provider_runtime_host
    publication_failed = False
    stop_preflight_failed = False
    original_verify = production_host_module.WorkbenchV2ApplicationPort.stop

    def fail_publication(_application, *, evidence) -> None:
        nonlocal publication_failed
        del evidence
        publication_failed = True
        raise RuntimeError("synthetic standard port publication failure")

    def fail_first_cleanup_preflight(candidate) -> None:
        nonlocal stop_preflight_failed
        if publication_failed and not stop_preflight_failed:
            stop_preflight_failed = True
            raise OSError("synthetic startup cleanup stop boundary failure")
        original_verify(candidate)

    monkeypatch.setattr(
        production_host_module.WorkbenchV2ApplicationPort,
        "issue_task_port",
        fail_publication,
    )
    monkeypatch.setattr(
        production_host_module.WorkbenchV2ApplicationPort,
        "stop",
        fail_first_cleanup_preflight,
    )

    try:
        with pytest.raises(ProductionHostStartupError) as raised:
            host.start()

        assert isinstance(raised.value.__cause__, RuntimeError)
        assert publication_failed is True
        assert stop_preflight_failed is True
        application = host._application
        assert application is not None
        assert application.lifecycle_phase == "active"
        assert host.phase is ProductionHostPhase.RUNNING
        assert host._published is None
        assert host._assembly.ocr_runtime_owner.closed is False
        assert provider._owner is not None
        assert host.terminal_zero_active is False

        host.stop()
        assert host.phase is ProductionHostPhase.STOPPED
        assert application.lifecycle_phase == "stopped"
        assert host._assembly.ocr_runtime_owner.closed is True
        assert provider._phase == "stopped"
        assert provider._owner is not None

        host.retire()
        assert host.phase is ProductionHostPhase.RETIRED
        assert provider._phase == "retired"
        assert provider._owner is None
        assert host.terminal_zero_active is True
    finally:
        if host.phase in {
            ProductionHostPhase.RUNNING,
            ProductionHostPhase.STOPPING,
        }:
            host.stop()
        if host.phase is ProductionHostPhase.STOPPED:
            host.retire()


def test_assembly_preserves_bundle_collision_and_rolls_back_ocr_owner(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    prepared: list[object] = []
    original_prepare = production_config_module.ManagedOcrProductionOwner.prepare

    def capture_prepare(cls, **kwargs):
        owner = original_prepare(**kwargs)
        prepared.append(owner)
        return owner

    monkeypatch.setattr(
        production_config_module.ManagedOcrProductionOwner,
        "prepare",
        classmethod(capture_prepare),
    )

    def collide(*_bundles):
        raise ProductionConfigError("sentinel managed bundle collision")

    monkeypatch.setattr(
        production_config_module,
        "_merge_managed_non_web_tool_bundles",
        collide,
    )

    with pytest.raises(
        ProductionConfigError,
        match="sentinel managed bundle collision",
    ):
        prepare_workbench_v2_production_host(
            roots=WorkbenchRoots.resolve(
                str(tmp_path / "collision-data"),
                str(repository_root),
            ),
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            checked_at_unix_ms=1_777_000_000_000,
        )

    assert len(prepared) == 1
    assert prepared[0].closed is True


def test_start_without_application_disposes_provider_and_ocr_preserving_cause(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "startup-failure-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    provider = host._assembly.provider_runtime_host

    def fail_kernel(**_kwargs):
        raise RuntimeError("sentinel kernel construction failure")

    monkeypatch.setattr(
        production_host_module,
        "create_workbench_v2_production_kernel",
        fail_kernel,
    )

    with pytest.raises(ProductionHostStartupError) as raised:
        host.start()

    assert isinstance(raised.value.__cause__, RuntimeError)
    assert str(raised.value.__cause__) == "sentinel kernel construction failure"
    assert provider._phase == "retired"
    assert provider._owner is None
    assert host._assembly.ocr_runtime_owner.closed is True
    assert host.phase is ProductionHostPhase.FAILED
    assert host.terminal_zero_active is True


def test_terminal_retire_rejects_running_host_without_changing_stop_semantics(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    host.start()
    with pytest.raises(ProductionHostError, match="must be stopped"):
        host.retire()
    assert host.phase is ProductionHostPhase.RUNNING
    host.stop()
    host.retire()
    assert host.phase is ProductionHostPhase.RETIRED


def test_host_retire_retries_same_stopped_kernel_after_preflight_failure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "retryable-retire-data"),
            str(repository_root),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    host.start()
    host.stop()
    application = host._application
    assert application is not None
    provider = host._assembly.provider_runtime_host
    original_preflight = (
        CurrentTaskProviderAdapter.retire
    )
    fail_once = True

    def fail_first_preflight(candidate) -> None:
        nonlocal fail_once
        if fail_once:
            fail_once = False
            raise OSError("synthetic host retirement preflight failure")
        original_preflight(candidate)

    monkeypatch.setattr(
        CurrentTaskProviderAdapter,
        "retire",
        fail_first_preflight,
    )

    with pytest.raises(OSError, match="synthetic host retirement preflight failure"):
        host.retire()

    assert application.lifecycle_phase == "stopped"
    assert host.phase is ProductionHostPhase.STOPPED
    assert host._assembly.ocr_runtime_owner.closed is True
    assert provider._phase == "stopped"
    assert provider._owner is not None

    host.retire()
    assert host.phase is ProductionHostPhase.RETIRED
    assert provider._phase == "retired"
    assert provider._owner is None


def test_unstarted_prepared_host_disposal_releases_its_provider_host(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(str(tmp_path / "data"), str(repository_root))
    host = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    prepared_provider_host = host._assembly.provider_runtime_host

    host.stop()
    host.retire()

    assert host.phase is ProductionHostPhase.RETIRED
    assert prepared_provider_host._phase == "retired"
    assert prepared_provider_host._owner is None
    replacement = prepare_workbench_v2_production_host(
        roots=roots,
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        checked_at_unix_ms=1_777_000_000_000,
    )
    replacement.start()
    replacement.stop()
    replacement.retire()


def test_prepare_rejects_catalog_changed_after_materialization_before_runtime_owners(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_grant, control_grant = _grants()
    repository_root = Path(__file__).resolve().parents[3]
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "catalog-fence-data"),
        str(repository_root),
    )
    authority = ManagedCatalogAuthority(roots.data_root)
    stale = authority.initialize()
    mutation = PutSkillMutation(
        entry_ref="skill.catalog.fence",
        desired_enabled=True,
        skill_ref="skill.catalog.fence",
        display_name="Catalog fence",
        description="Prove materialized catalog identity remains exact.",
        content_utf8="# Catalog fence\n",
    )
    request_sha256 = catalog_mutation_request_sha256(
        expected_revision=stale.catalog_revision,
        mutation=mutation,
    )
    authority.apply_mutation(
        mutation,
        expected_revision=stale.catalog_revision,
        command_ref="control.catalog.test.production-fence",
        request_sha256=request_sha256,
        applied_at_unix_ms=1_777_300_000_000,
    )

    def forbidden_ocr_prepare(*_args, **_kwargs):
        raise AssertionError("stale assembly prepared an OCR owner")

    monkeypatch.setattr(
        production_config_module.ManagedOcrProductionOwner,
        "prepare",
        forbidden_ocr_prepare,
    )

    with pytest.raises(
        ProductionConfigError,
        match="changed after runtime materialization",
    ):
        prepare_workbench_v2_production_host(
            roots=roots,
            task_callers={"terminal": task_grant},
            control_callers={"owner": control_grant},
            expected_managed_catalog_snapshot=stale,
            checked_at_unix_ms=1_777_300_000_000,
        )


@pytest.mark.parametrize("cancel_after_ack", (False, True), ids=("completed", "cancel-after-ack"))
def test_production_attachment_uses_original_authorities_and_survives_final_cleanup(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    cancel_after_ack: bool,
) -> None:
    from threading import Event

    from tests.yichen_llm_workbench.current_runtime import current_kernel_fixture as fixture_module
    from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
    from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import (
        proposal_response, task_state,
    )

    attachment_visible, release_review = Event(), Event()
    ack_visible, release_ack, cancellation_started = Event(), Event(), Event()
    operations, acknowledgements, disclosed_images = [], [], []
    bundle, descriptor_ref, transport = _production_attachment_bundle()
    original_invoke = transport.invoke
    original_ack = transport.acknowledge_artifacts
    prepare = fixture_module.prepare_workbench_v2_production_host

    def prepare_with_tool_scope(**kwargs):
        # Use the public assembly setting, not an injected route or authority.
        return prepare(**kwargs, task_port_non_web_tool_refs={
            "port:current-kernel-fixture": (descriptor_ref,),
        })

    def invoke(transport_request, *, control):
        operations.append((transport_request.operation, cancellation_started.is_set()))
        return original_invoke(transport_request, control=control)

    def acknowledge(ack, *, control):
        receipt = original_ack(ack, control=control)
        acknowledgements.append((ack, receipt))
        if cancel_after_ack:
            ack_visible.set()
            assert release_ack.wait(30), "Cancellation did not release the original ACK"
        return receipt

    def respond(request):
        state = task_state(request)
        assert descriptor_ref in {item["descriptor_ref"] for item in state["tools"]}
        if not state["history"]:
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Acquire the canonical PNG attachment.",
                "tool_call": {"descriptor_ref": descriptor_ref,
                              "arguments": {"base_revision": 1, "action": {}}},
            }})
        assert any(item["kind"] == "tool" for item in state["history"])
        [image] = fixture.kernel.coordinator.sessions()[0].artifacts
        assert image.artifact_ref in state["evidence_refs"]
        disclosed_images.append(image)
        attachment_visible.set()
        assert release_review.wait(30), "Attachment inspection did not release review"
        return proposal_response({"kind": "terminal", "proposal": {
            "disposition": "completed",
            "summary": "The external PNG is preserved as a canonical artifact.",
            "acceptance_review": [{"review_note": "Verified the committed PNG.",
                                   "evidence_refs": [image.artifact_ref]}],
            "overall_evidence_refs": [image.artifact_ref],
            "self_review": "Checked artifact identity without inferring image contents.",
        }})

    monkeypatch.setattr(transport, "invoke", invoke)
    monkeypatch.setattr(transport, "acknowledge_artifacts", acknowledge)
    monkeypatch.setattr(fixture_module, "prepare_workbench_v2_production_host", prepare_with_tool_scope)
    with current_kernel_fixture(
        tmp_path, monkeypatch, respond, managed_non_web_tools=bundle,
    ) as fixture:
        submitted = fixture.task.call({
            "schema_version": "2.0", "operation": "llm.task.submit",
            "caller_idempotency_key": "production-canonical-attachment",
            "task_port_ref": "port:current-kernel-fixture",
            "goal": "Preserve the package PNG as a canonical artifact.",
            "acceptance_contract": {
                "summary": "A controller-committed external attachment is available.",
                "criteria": ["The package tool produced a committed image/png artifact."],
            },
        })
        assert submitted.admitted, submitted
        [session] = fixture.kernel.coordinator.sessions()
        try:
            milestone = ack_visible if cancel_after_ack else attachment_visible
            assert milestone.wait(30), (session.summary, session.errors)
            runtime = fixture.kernel._current_tool_runtime
            assert runtime._kernel is fixture.kernel
            assert runtime._artifact_store is fixture.kernel.artifact_store
            assert runtime._backends[descriptor_ref] is bundle.backends[descriptor_ref]
            [scope] = [
                value for (execution, _attempt), value in runtime._attachments.items()
                if execution == session.execution_id
            ]
            assert scope.owner is session.owner
            assert scope.request.owner_epoch == session.owner.snapshot().version.owner_epoch
            assert scope.request.descriptor_ref == descriptor_ref
            [proof] = scope.commits.values()
            [ack, receipt] = acknowledgements[0]
            assert ack.commits == (proof,)
            assert receipt.ack_sha256 == ack.ack_sha256
            assert receipt.attempt_ref == proof.attempt_ref
            assert receipt.acknowledged
            image = proof.artifact
            assert image.media_type == "image/png"
            assert fixture.kernel.artifact_store.read_artifact(session.execution_id, image) == _PRODUCTION_ATTACHMENT_BYTES
            with pytest.raises(OSError):
                fixture.kernel.artifact_store.read_artifact("foreign-task", image)
            if cancel_after_ack:
                cancellation_started.set()
                cancelled = fixture.task.call({
                    "schema_version": "2.0", "operation": "llm.task.cancel",
                    "caller_idempotency_key": "cancel-after-original-ack",
                    "execution_ref": submitted.execution_ref,
                    "reason": "Cancel after the original attachment ACK.",
                })
                assert cancelled.error is None, cancelled
            release_ack.set()
            release_review.set()
            assert session.done.wait(30), (session.summary, session.errors)
            expected = "cancelled" if cancel_after_ack else "completed"
            assert session.terminal_disposition.value == expected
            assert session.owner.snapshot().status.value == "retired"
            assert operations == [("execute", False)]
            assert len(acknowledgements) == 1
            assert len(fixture.calls) == (1 if cancel_after_ack else 2)
            assert disclosed_images == ([] if cancel_after_ack else [image])
            assert session.acceptance_coverage_verified is (not cancel_after_ack)
            assert session.structured_self_review_committed is (not cancel_after_ack)
            events = fixture.kernel.journal.read(session.execution_id).events
            results = [event for event in events if event.location.kind == "tool_result"]
            assert len(results) == 1
            assert results[0].payload["attempt_ref"] == proof.attempt_ref
            assert results[0].payload["outcome_known"] is True
            assert results[0].payload["state"] == "succeeded"
            assert session.final_usage.unknown_dimensions() == ()
            [report] = fixture.task.call({
                "schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "limit": 1,
            }).reports
            assert report.execution_ref == submitted.execution_ref
            assert report.terminal_disposition.value == expected
            assert any((item.sha256, item.media_type, item.size_bytes) ==
                       (image.sha256, image.media_type, image.size_bytes) for item in report.artifacts)
            acknowledged = fixture.task.call({
                "schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                "caller_idempotency_key": "production-canonical-attachment-report-ack",
                "report_ref": report.report_ref, "disposition": "accepted",
            })
            assert acknowledged.acknowledged
            assert fixture.kernel.artifact_store.read_artifact(session.execution_id, image) == _PRODUCTION_ATTACHMENT_BYTES
            assert not list(fixture.data_root.rglob("ledger"))
        finally:
            release_ack.set()
            release_review.set()
