from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from core.shared.sequence_tool_groups import (
    BROWSER_PACKAGE_ID as BROWSER_SERVICE_PACKAGE_ID,
    BROWSER_PACKAGE_SHA256 as BROWSER_SERVICE_PACKAGE_DIGEST,
    BROWSER_PACKAGE_VERSION as BROWSER_SERVICE_PACKAGE_VERSION,
)

from ..tool_package import ToolPackageManifest
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .managed_runtime import (
    ManagedRuntimeVerificationState,
    ToolPackageRuntimeBinding,
    ToolPackageRuntimeHandlerBinding,
    ToolPackageRuntimeRegistration,
)
from .management_catalog import (
    ManagedToolPackageEntry,
    PutToolPackageMutation,
    ToolPackageProfileBinding,
)
from .tools.package_adapter import ToolPackageDescriptorAdapter
from .tools.generic_package_host import (
    CanonicalToolArtifactIngestor,
    GenericToolPackageTransport,
    build_tool_package_runtime_registration,
)
from .tools.result_projection import (
    default_tool_output_projection_policy,
    tool_result_reservation_bytes,
)


BROWSER_SERVICE_ENTRY_REF = "tool-package.browser.service.v2"
BROWSER_SERVICE_HOST_AUTHORITY_REF = "host:browser.service.standard-tool.v2"
BEICHEN_TARGET_HOST_AUTHORITY_REF = "host:beichen.target.standard-tool.v1"
BROWSER_SERVICE_HOST_OPERATION = "llm.workbench.tool_packages.call"
BROWSER_SERVICE_HANDLER_REFS = (
    "browser_service.acquire",
    "browser_service.act",
    "browser_service.cancel",
    "browser_service.capture",
    "browser_service.close",
    "browser_service.dom_source_fragment",
    "browser_service.extract",
    "browser_service.find",
    "browser_service.navigate",
    "browser_service.observe",
    "browser_service.open",
    "browser_service.reconcile",
    "browser_service.refresh",
    "browser_service.release",
    "browser_service.status",
    "browser_service.wait",
)
BROWSER_SERVICE_BINDING_REF = "binding:browser.service.v2.standard-tool-host"
BROWSER_SERVICE_VERIFICATION_STATE = ManagedRuntimeVerificationState.VERIFIED

BEICHEN_TARGET_ENTRY_REF = "tool-package.beichen.target.v1"
BEICHEN_TARGET_PACKAGE_ID = "beichen.target"
BEICHEN_TARGET_PACKAGE_VERSION = 1
BEICHEN_TARGET_PACKAGE_DIGEST = (
    "0dc4f5e9d9702980c0713998879c477d49e0509fe772e22d0e74787c9182883d"
)
BEICHEN_TARGET_HANDLER_REFS = (
    "beichen_target.read",
    "beichen_target.write",
)
BEICHEN_TARGET_BINDING_REF = "binding:beichen.target.v1.standard-tool-host"

RESOURCE_STRUCTURE_ENTRY_REF = "tool-package.resource-index.structure.v1"
RESOURCE_STRUCTURE_PACKAGE_ID = "resource_index.structure"
RESOURCE_STRUCTURE_PACKAGE_VERSION = 1
RESOURCE_STRUCTURE_PACKAGE_DIGEST = (
    "69c14243e124c37384cbb57a364304a3f02a75982274d742ecb783bf4d66b63d"
)
RESOURCE_STRUCTURE_HANDLER_REFS = (
    "resource.structure.complete_structure",
    "resource.structure.read_directory",
    "resource.structure.read_directory_full_page",
)
RESOURCE_STRUCTURE_BINDING_REF = (
    "binding:resource-index.structure.v1.standard-tool-host"
)

_PAGE_READ_HANDLERS = frozenset(
    {
        "browser_service.capture",
        "browser_service.dom_source_fragment",
        "browser_service.extract",
        "browser_service.find",
        "browser_service.navigate",
        "browser_service.observe",
        "browser_service.open",
        "browser_service.refresh",
        "browser_service.wait",
    }
)
_SITE_RATE_HANDLERS = frozenset(
    {
        "browser_service.navigate",
        "browser_service.open",
        "browser_service.refresh",
    }
)
_BINARY_ARTIFACT_LIMITS = {
    "browser_service.capture": 8 * 1_048_576,
    "browser_service.dom_source_fragment": 128 * 1_024,
    "browser_service.extract": 128 * 1_024,
    "browser_service.observe": 128 * 1_024,
}


class ManagedPackageDeclarationError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class BrowserServiceManagedPackageDeclaration:
    manifest: ToolPackageManifest
    binding: ToolPackageRuntimeBinding
    profiles: tuple[ToolAttemptReservationProfile, ...]
    mutation: PutToolPackageMutation


@dataclass(frozen=True, slots=True)
class BeichenTargetManagedPackageDeclaration:
    manifest: ToolPackageManifest
    binding: ToolPackageRuntimeBinding
    profiles: tuple[ToolAttemptReservationProfile, ...]
    mutation: PutToolPackageMutation


@dataclass(frozen=True, slots=True)
class ResourceStructureManagedPackageDeclaration:
    manifest: ToolPackageManifest
    binding: ToolPackageRuntimeBinding
    profiles: tuple[ToolAttemptReservationProfile, ...]
    mutation: PutToolPackageMutation


def beichen_target_managed_package_declaration(
    resource_root: str | Path,
) -> BeichenTargetManagedPackageDeclaration:
    manifest = _load_beichen_target_manifest(resource_root)
    binding = ToolPackageRuntimeBinding.create(
        binding_ref=BEICHEN_TARGET_BINDING_REF,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        host_authority_ref=BEICHEN_TARGET_HOST_AUTHORITY_REF,
        permission_authority_ref="permission:beichen.target.standard-tool.v1",
        permission_refs=("permission:beichen.target.bound-file.v1",),
        authorization_policy_ref="policy:beichen.target.task-binding.v1",
        sandbox_policy_ref="policy:beichen.target.controlled-file-registry.v1",
        network_policy_ref="policy:beichen.target.no-network.v1",
        credential_authority_ref=None,
        managed_asset_refs=("tool-package:beichen.target.v1:manifest",),
        handler_bindings=tuple(
            ToolPackageRuntimeHandlerBinding(
                handler_ref=handler,
                host_operation=BROWSER_SERVICE_HOST_OPERATION,
            )
            for handler in BEICHEN_TARGET_HANDLER_REFS
        ),
        v2_attempt_protocol=True,
        request_bound_control=True,
        stable_idempotency=True,
        measured_usage=True,
        measurement_provenance=True,
        canonical_binary_ingest=True,
        artifact_commit_ack=True,
        caller_identity_binding=True,
        checked_at_unix_ms=0,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    tool_by_handler = {tool.handler_ref: tool for tool in manifest.tools}
    profiles = tuple(
        _beichen_target_attempt_profile(
            descriptor=descriptor,
            max_result_bytes=tool_by_handler[
                descriptor.origin.package_handler_ref
            ].max_result_bytes,
        )
        for descriptor in descriptors
    )
    profile_by_descriptor = {item.descriptor_ref: item for item in profiles}
    descriptor_by_handler = {
        descriptor.origin.package_handler_ref: descriptor
        for descriptor in descriptors
    }
    entry = ManagedToolPackageEntry(
        entry_ref=BEICHEN_TARGET_ENTRY_REF,
        desired_enabled=True,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        binding_ref=binding.binding_ref,
        binding_sha256=binding.binding_sha256,
        profile_bindings=tuple(
            ToolPackageProfileBinding(
                handler_ref=handler,
                profile_ref=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_ref,
                profile_sha256=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_sha256,
            )
            for handler in BEICHEN_TARGET_HANDLER_REFS
        ),
    )
    return BeichenTargetManagedPackageDeclaration(
        manifest=manifest,
        binding=binding,
        profiles=profiles,
        mutation=PutToolPackageMutation(entry=entry),
    )


def build_beichen_target_runtime_registration(
    resource_root: str | Path,
    *,
    transport: GenericToolPackageTransport,
    artifact_ingestor: CanonicalToolArtifactIngestor,
) -> ToolPackageRuntimeRegistration:
    declaration = beichen_target_managed_package_declaration(resource_root)
    return build_tool_package_runtime_registration(
        entry_ref=BEICHEN_TARGET_ENTRY_REF,
        manifest=declaration.manifest,
        binding=declaration.binding,
        profiles=declaration.profiles,
        transport=transport,
        artifact_ingestor=artifact_ingestor,
        verification_state=ManagedRuntimeVerificationState.VERIFIED,
    )


def resource_structure_managed_package_declaration(
    resource_root: str | Path,
) -> ResourceStructureManagedPackageDeclaration:
    manifest = _load_resource_structure_manifest(resource_root)
    binding = ToolPackageRuntimeBinding.create(
        binding_ref=RESOURCE_STRUCTURE_BINDING_REF,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        host_authority_ref="host:resource-index.structure.standard-tool.v1",
        permission_authority_ref=(
            "permission:resource-index.structure.standard-tool.v1"
        ),
        permission_refs=("permission:resource-index.structure.bound-task.v1",),
        authorization_policy_ref=(
            "policy:resource-index.structure.task-binding.v1"
        ),
        sandbox_policy_ref="policy:resource-index.structure.bound-root.v1",
        network_policy_ref="policy:resource-index.structure.no-network.v1",
        credential_authority_ref=None,
        managed_asset_refs=("tool-package:resource-index.structure.v1:manifest",),
        handler_bindings=tuple(
            ToolPackageRuntimeHandlerBinding(
                handler_ref=handler,
                host_operation=BROWSER_SERVICE_HOST_OPERATION,
            )
            for handler in RESOURCE_STRUCTURE_HANDLER_REFS
        ),
        v2_attempt_protocol=True,
        request_bound_control=True,
        stable_idempotency=True,
        measured_usage=True,
        measurement_provenance=True,
        canonical_binary_ingest=True,
        artifact_commit_ack=True,
        caller_identity_binding=True,
        checked_at_unix_ms=0,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    tool_by_handler = {tool.handler_ref: tool for tool in manifest.tools}
    profiles = tuple(
        _resource_structure_attempt_profile(
            descriptor=descriptor,
            max_result_bytes=tool_by_handler[
                descriptor.origin.package_handler_ref
            ].max_result_bytes,
        )
        for descriptor in descriptors
    )
    profile_by_descriptor = {item.descriptor_ref: item for item in profiles}
    descriptor_by_handler = {
        descriptor.origin.package_handler_ref: descriptor
        for descriptor in descriptors
    }
    entry = ManagedToolPackageEntry(
        entry_ref=RESOURCE_STRUCTURE_ENTRY_REF,
        desired_enabled=True,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        binding_ref=binding.binding_ref,
        binding_sha256=binding.binding_sha256,
        profile_bindings=tuple(
            ToolPackageProfileBinding(
                handler_ref=handler,
                profile_ref=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_ref,
                profile_sha256=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_sha256,
            )
            for handler in RESOURCE_STRUCTURE_HANDLER_REFS
        ),
    )
    return ResourceStructureManagedPackageDeclaration(
        manifest=manifest,
        binding=binding,
        profiles=profiles,
        mutation=PutToolPackageMutation(entry=entry),
    )


def build_resource_structure_runtime_registration(
    resource_root: str | Path,
    *,
    transport: GenericToolPackageTransport,
    artifact_ingestor: CanonicalToolArtifactIngestor,
) -> ToolPackageRuntimeRegistration:
    declaration = resource_structure_managed_package_declaration(resource_root)
    return build_tool_package_runtime_registration(
        entry_ref=RESOURCE_STRUCTURE_ENTRY_REF,
        manifest=declaration.manifest,
        binding=declaration.binding,
        profiles=declaration.profiles,
        transport=transport,
        artifact_ingestor=artifact_ingestor,
        verification_state=ManagedRuntimeVerificationState.VERIFIED,
    )


def browser_service_managed_package_declaration(
    resource_root: str | Path,
) -> BrowserServiceManagedPackageDeclaration:
    """Freeze the released package, host binding, and Workbench budget policy."""

    manifest = _load_browser_manifest(resource_root)
    binding = ToolPackageRuntimeBinding.create(
        binding_ref=BROWSER_SERVICE_BINDING_REF,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        host_authority_ref=BROWSER_SERVICE_HOST_AUTHORITY_REF,
        permission_authority_ref="permission:browser.service.standard-tool.v2",
        permission_refs=(
            "permission:browser.service.artifact-egress.v2",
            "permission:browser.service.invoke.v2",
        ),
        authorization_policy_ref="policy:browser.service.authenticated-caller.v2",
        sandbox_policy_ref="policy:browser.service.service-owned-state.v2",
        network_policy_ref="policy:browser.service.site-policy.v2",
        credential_authority_ref=None,
        managed_asset_refs=("tool-package:browser.service.v2:manifest",),
        handler_bindings=tuple(
            ToolPackageRuntimeHandlerBinding(
                handler_ref=handler,
                host_operation=BROWSER_SERVICE_HOST_OPERATION,
            )
            for handler in BROWSER_SERVICE_HANDLER_REFS
        ),
        v2_attempt_protocol=True,
        request_bound_control=True,
        stable_idempotency=True,
        measured_usage=True,
        measurement_provenance=True,
        canonical_binary_ingest=True,
        artifact_commit_ack=True,
        caller_identity_binding=True,
        checked_at_unix_ms=0,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(
        manifest,
        binding.descriptor_binding(),
    )
    descriptor_by_handler = {
        descriptor.origin.package_handler_ref: descriptor
        for descriptor in descriptors
    }
    tool_by_handler = {tool.handler_ref: tool for tool in manifest.tools}
    profiles = tuple(
        _browser_attempt_profile(
            descriptor=descriptor_by_handler[handler],
            max_result_bytes=tool_by_handler[handler].max_result_bytes,
        )
        for handler in BROWSER_SERVICE_HANDLER_REFS
    )
    profile_by_descriptor = {item.descriptor_ref: item for item in profiles}
    entry = ManagedToolPackageEntry(
        entry_ref=BROWSER_SERVICE_ENTRY_REF,
        desired_enabled=True,
        package_id=manifest.package_id,
        package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        binding_ref=binding.binding_ref,
        binding_sha256=binding.binding_sha256,
        profile_bindings=tuple(
            ToolPackageProfileBinding(
                handler_ref=handler,
                profile_ref=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_ref,
                profile_sha256=profile_by_descriptor[
                    descriptor_by_handler[handler].descriptor_ref
                ].profile_sha256,
            )
            for handler in BROWSER_SERVICE_HANDLER_REFS
        ),
    )
    return BrowserServiceManagedPackageDeclaration(
        manifest=manifest,
        binding=binding,
        profiles=profiles,
        mutation=PutToolPackageMutation(entry=entry),
    )


def build_browser_service_runtime_registration(
    resource_root: str | Path,
    *,
    transport: GenericToolPackageTransport,
    artifact_ingestor: CanonicalToolArtifactIngestor,
) -> ToolPackageRuntimeRegistration:
    """Bind the verified release to its injected generic host route."""

    declaration = browser_service_managed_package_declaration(resource_root)
    return build_tool_package_runtime_registration(
        entry_ref=BROWSER_SERVICE_ENTRY_REF,
        manifest=declaration.manifest,
        binding=declaration.binding,
        profiles=declaration.profiles,
        transport=transport,
        artifact_ingestor=artifact_ingestor,
        verification_state=BROWSER_SERVICE_VERIFICATION_STATE,
    )


def _load_browser_manifest(resource_root: str | Path) -> ToolPackageManifest:
    try:
        root = Path(resource_root).resolve(strict=True)
        manifest_path = (
            root / "tool_packages" / "browser.service" / "manifest.json"
        ).resolve(strict=True)
        manifest_path.relative_to(root)
        manifest = ToolPackageManifest.model_validate_json(
            manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, ValueError) as error:
        raise ManagedPackageDeclarationError(
            "browser.service manifest is unavailable or invalid"
        ) from error
    handlers = tuple(sorted(tool.handler_ref for tool in manifest.tools))
    host_bindings = tuple(
        sorted((tool.handler_ref, tool.host_operation) for tool in manifest.tools)
    )
    if (
        manifest.package_id != BROWSER_SERVICE_PACKAGE_ID
        or manifest.package_version != BROWSER_SERVICE_PACKAGE_VERSION
        or manifest.package_digest != BROWSER_SERVICE_PACKAGE_DIGEST
        or handlers != BROWSER_SERVICE_HANDLER_REFS
        or host_bindings
        != tuple((handler, BROWSER_SERVICE_HOST_OPERATION) for handler in handlers)
    ):
        raise ManagedPackageDeclarationError(
            "browser.service manifest differs from its approved release"
        )
    return manifest


def _load_beichen_target_manifest(resource_root: str | Path) -> ToolPackageManifest:
    try:
        root = Path(resource_root).resolve(strict=True)
        manifest_path = (
            root / "tool_packages" / "beichen.target" / "manifest.json"
        ).resolve(strict=True)
        manifest_path.relative_to(root)
        manifest = ToolPackageManifest.model_validate_json(
            manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, ValueError) as error:
        raise ManagedPackageDeclarationError(
            "beichen.target manifest is unavailable or invalid"
        ) from error
    handlers = tuple(sorted(tool.handler_ref for tool in manifest.tools))
    host_bindings = tuple(
        sorted((tool.handler_ref, tool.host_operation) for tool in manifest.tools)
    )
    if (
        manifest.package_id != BEICHEN_TARGET_PACKAGE_ID
        or manifest.package_version != BEICHEN_TARGET_PACKAGE_VERSION
        or manifest.package_digest != BEICHEN_TARGET_PACKAGE_DIGEST
        or handlers != BEICHEN_TARGET_HANDLER_REFS
        or host_bindings
        != tuple(
            (handler, BROWSER_SERVICE_HOST_OPERATION) for handler in handlers
        )
    ):
        raise ManagedPackageDeclarationError(
            "beichen.target manifest differs from its approved release"
        )
    return manifest


def _load_resource_structure_manifest(
    resource_root: str | Path,
) -> ToolPackageManifest:
    try:
        root = Path(resource_root).resolve(strict=True)
        manifest_path = (
            root / "tool_packages" / "resource_index.structure" / "manifest.json"
        ).resolve(strict=True)
        manifest_path.relative_to(root)
        manifest = ToolPackageManifest.model_validate_json(
            manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, ValueError) as error:
        raise ManagedPackageDeclarationError(
            "resource_index.structure manifest is unavailable or invalid"
        ) from error
    handlers = tuple(sorted(tool.handler_ref for tool in manifest.tools))
    host_bindings = tuple(
        sorted((tool.handler_ref, tool.host_operation) for tool in manifest.tools)
    )
    if (
        manifest.package_id != RESOURCE_STRUCTURE_PACKAGE_ID
        or manifest.package_version != RESOURCE_STRUCTURE_PACKAGE_VERSION
        or manifest.package_digest != RESOURCE_STRUCTURE_PACKAGE_DIGEST
        or handlers != RESOURCE_STRUCTURE_HANDLER_REFS
        or host_bindings
        != tuple(
            (handler, BROWSER_SERVICE_HOST_OPERATION)
            for handler in RESOURCE_STRUCTURE_HANDLER_REFS
        )
        or any(
            tool.completes_run_on_success
            or tool.completes_run_on_success_when is not None
            for tool in manifest.tools
        )
    ):
        raise ManagedPackageDeclarationError(
            "resource_index.structure manifest differs from its approved release"
        )
    return manifest


def _beichen_target_attempt_profile(
    *, descriptor, max_result_bytes: int
) -> ToolAttemptReservationProfile:
    handler_ref = descriptor.origin.package_handler_ref
    if handler_ref not in BEICHEN_TARGET_HANDLER_REFS:
        raise ManagedPackageDeclarationError("Beichen target descriptor is invalid")
    return ToolAttemptReservationProfile.create(
        profile_ref=f"attempt-profile:beichen.target.v1:{handler_ref}",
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
            **tool_result_reservation_bytes(
                canonical_max_bytes=max_result_bytes,
                policy=default_tool_output_projection_policy(),
                backend_database_write_max_bytes=max_result_bytes * 2,
            ),
            step_working_set_bytes=max_result_bytes * 2,
        ),
    )


def _resource_structure_attempt_profile(
    *, descriptor, max_result_bytes: int
) -> ToolAttemptReservationProfile:
    handler_ref = descriptor.origin.package_handler_ref
    if handler_ref not in RESOURCE_STRUCTURE_HANDLER_REFS:
        raise ManagedPackageDeclarationError(
            "resource structure descriptor is invalid"
        )
    return ToolAttemptReservationProfile.create(
        profile_ref=(
            f"attempt-profile:resource-index.structure.v1:{handler_ref}"
        ),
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
            page_reads=int(handler_ref != "resource.structure.complete_structure"),
            **tool_result_reservation_bytes(
                canonical_max_bytes=max_result_bytes,
                policy=default_tool_output_projection_policy(),
                backend_database_write_max_bytes=max_result_bytes * 2,
            ),
            step_working_set_bytes=max_result_bytes * 2,
        ),
    )


def _browser_attempt_profile(
    *,
    descriptor,
    max_result_bytes: int,
) -> ToolAttemptReservationProfile:
    handler_ref = descriptor.origin.package_handler_ref
    if handler_ref is None:
        raise ManagedPackageDeclarationError("Browser descriptor lacks a handler")
    binary_bytes = _BINARY_ARTIFACT_LIMITS.get(handler_ref, 0)
    durable_bytes = max_result_bytes + binary_bytes
    return ToolAttemptReservationProfile.create(
        profile_ref=f"attempt-profile:browser.service.v2:{handler_ref}",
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
            page_reads=int(handler_ref in _PAGE_READ_HANDLERS),
            site_rate_units=int(handler_ref in _SITE_RATE_HANDLERS),
            **tool_result_reservation_bytes(
                canonical_max_bytes=max_result_bytes,
                policy=default_tool_output_projection_policy(),
                backend_artifact_max_bytes=binary_bytes,
                backend_database_write_max_bytes=durable_bytes + max_result_bytes,
            ),
            step_working_set_bytes=durable_bytes + max_result_bytes,
        ),
    )


__all__ = [
    "BEICHEN_TARGET_BINDING_REF",
    "BEICHEN_TARGET_ENTRY_REF",
    "BEICHEN_TARGET_HANDLER_REFS",
    "BEICHEN_TARGET_PACKAGE_DIGEST",
    "BEICHEN_TARGET_PACKAGE_ID",
    "BEICHEN_TARGET_PACKAGE_VERSION",
    "BROWSER_SERVICE_BINDING_REF",
    "BROWSER_SERVICE_ENTRY_REF",
    "BROWSER_SERVICE_HANDLER_REFS",
    "BROWSER_SERVICE_HOST_OPERATION",
    "BROWSER_SERVICE_PACKAGE_DIGEST",
    "BROWSER_SERVICE_PACKAGE_ID",
    "BROWSER_SERVICE_PACKAGE_VERSION",
    "BROWSER_SERVICE_VERIFICATION_STATE",
    "BrowserServiceManagedPackageDeclaration",
    "BeichenTargetManagedPackageDeclaration",
    "ManagedPackageDeclarationError",
    "RESOURCE_STRUCTURE_BINDING_REF",
    "RESOURCE_STRUCTURE_ENTRY_REF",
    "RESOURCE_STRUCTURE_HANDLER_REFS",
    "RESOURCE_STRUCTURE_PACKAGE_DIGEST",
    "RESOURCE_STRUCTURE_PACKAGE_ID",
    "RESOURCE_STRUCTURE_PACKAGE_VERSION",
    "ResourceStructureManagedPackageDeclaration",
    "beichen_target_managed_package_declaration",
    "browser_service_managed_package_declaration",
    "build_beichen_target_runtime_registration",
    "build_browser_service_runtime_registration",
    "build_resource_structure_runtime_registration",
    "resource_structure_managed_package_declaration",
]
