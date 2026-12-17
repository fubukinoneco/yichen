"""Prepare caller-owned JSON tools with the existing package/profile factories."""
from __future__ import annotations

import json
from typing import Annotated, Literal

from pydantic import Field, model_validator

from ..tool_package import (
    MAX_PACKAGES_PER_REQUEST,
    MAX_TOOLS_PER_PACKAGE,
    ToolPackageManifest,
    ToolPackageTool,
    tool_package_digest,
)
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .contracts import TaskOriginKind, WorkbenchV2Contract, canonical_sha256
from .managed_runtime import ToolPackageRuntimeBinding, ToolPackageRuntimeHandlerBinding
from .management_catalog import ManagedToolPackageEntry, ToolPackageProfileBinding
from .standard_port_contracts import StandardTaskCallerGrant
from .task_runtime_attachments import NATIVE_TASK_DRAFT_OPERATION
from .task_tool_transport import NativeTaskPackageDeclaration
from .tools.package_adapter import ToolPackageDescriptorAdapter


_REF = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"
_PACKAGE = r"^[a-z][a-z0-9_.-]{0,127}$"
_SEQUENCE_OPERATION = "sequence.mcp.execute"


class SequenceMcpTaskSelector(WorkbenchV2Contract):
    package_id: str = Field(pattern=r"^user\.tools\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$", max_length=128)
    resource_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class PrivateToolReservationDraft(WorkbenchV2Contract):
    handler_ref: str = Field(pattern=_REF)
    reservation: dict[str, Annotated[int, Field(ge=0, strict=True)]] = Field(min_length=1, max_length=16)


class PrivateToolPackageDraft(WorkbenchV2Contract):
    package_id: str = Field(pattern=_PACKAGE)
    package_version: int = Field(ge=1, strict=True)
    tools: tuple[ToolPackageTool, ...] = Field(min_length=1, max_length=MAX_TOOLS_PER_PACKAGE)
    reservations: tuple[PrivateToolReservationDraft, ...] = Field(
        min_length=1, max_length=MAX_TOOLS_PER_PACKAGE)

    @model_validator(mode="after")
    def exact_reservations(self):
        handlers = tuple(tool.handler_ref for tool in self.tools)
        profiles = tuple(profile.handler_ref for profile in self.reservations)
        if (len(set(handlers)) != len(handlers) or len(set(profiles)) != len(profiles)
                or set(handlers) != set(profiles)
                or any(tool.host_operation is None for tool in self.tools)):
            raise ValueError("private tools require exact handlers, operations and reservations")
        return self


class PrivateToolDeclarationDraft(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    packages: tuple[PrivateToolPackageDraft, ...] = Field(
        min_length=1, max_length=MAX_PACKAGES_PER_REQUEST)

    @model_validator(mode="after")
    def unique_packages(self):
        keys = tuple(package.package_id for package in self.packages)
        if len(set(keys)) != len(keys):
            raise ValueError("private tools cannot declare a package twice")
        return self


class PrivateToolBindingDeclaration(WorkbenchV2Contract):
    package_id: str = Field(pattern=_REF)
    package_version: int = Field(ge=1, strict=True)
    package_digest: str = Field(pattern=r"^[0-9a-f]{64}$")
    handler_ref: str = Field(pattern=_REF)
    host_operation: str = Field(pattern=_REF)
    max_result_bytes: int = Field(ge=1, strict=True)


class PreparedPrivateToolDeclaration(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    declaration_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    packages: tuple[NativeTaskPackageDeclaration, ...] = Field(
        min_length=1, max_length=MAX_PACKAGES_PER_REQUEST)
    bindings: tuple[PrivateToolBindingDeclaration, ...] = Field(
        min_length=1, max_length=MAX_PACKAGES_PER_REQUEST * MAX_TOOLS_PER_PACKAGE)


def prepare_component_private_tools(*, caller, component_id, declaration):
    """Native supplies the authenticated caller, never caller-owned authority flags."""
    if (type(caller) is not StandardTaskCallerGrant
            or caller.origin.origin_kind is not TaskOriginKind.COMPONENT
            or caller.remote_provenance is not None
            or (caller.producer_binding is not None
                and caller.producer_binding.component_id != component_id)):
        raise ValueError("private preparation requires the original local component grant")
    draft = PrivateToolDeclarationDraft.model_validate_json(json.dumps(declaration))
    if any(tool.host_operation == _SEQUENCE_OPERATION for package in draft.packages for tool in package.tools):
        raise ValueError("Sequence MCP requires an explicitly installed native Module selector")
    return _prepared_declaration(draft, owner_id=component_id,
        owner_scope=_component_owner_scope(caller, component_id))


def _component_owner_scope(caller, component_id):
    return "private-tools:" + canonical_sha256({
        "owner": caller.origin.owner.model_dump(mode="json"),
        "caller_ref": caller.origin.caller_ref,
        "component_id": component_id,
        "producer_binding": (None if caller.producer_binding is None
            else caller.producer_binding.model_dump(mode="json")),
    })


def prepare_beichen_task_draft(*, caller, declaration):
    """Reuse the original private package factory with Beichen's own local Task origin."""
    if (type(caller) is not StandardTaskCallerGrant
            or caller.origin.origin_kind is not TaskOriginKind.BEICHEN
            or caller.origin.owner.owner_namespace != "desktop.beichen"
            or caller.remote_provenance is not None or caller.producer_binding is not None):
        raise ValueError("Task draft preparation requires the original native Beichen grant")
    draft = PrivateToolDeclarationDraft.model_validate_json(json.dumps(declaration))
    if any(tool.host_operation != NATIVE_TASK_DRAFT_OPERATION for package in draft.packages for tool in package.tools):
        raise ValueError("Beichen's native loan can bind only its own delegated Task draft")
    return _prepared_declaration(draft, owner_id="beichen", owner_scope=_beichen_draft_scope(caller))


def _beichen_draft_scope(caller):
    return "private-tools:" + canonical_sha256({
        "owner": caller.origin.owner.model_dump(mode="json"), "caller_ref": caller.origin.caller_ref,
        "purpose": NATIVE_TASK_DRAFT_OPERATION,
    })


def _prepared_declaration(draft, *, owner_id, owner_scope):
    packages = tuple(_prepare_package(package, component_id=owner_id, owner_scope=owner_scope)
        for package in sorted(draft.packages, key=lambda package: package.package_id))
    payload = _prepared_payload(packages)
    return PreparedPrivateToolDeclaration.model_validate_json(json.dumps({
        **payload, "declaration_sha256": canonical_sha256({"owner_scope": owner_scope, **payload})}))


def _prepared_payload(packages):
    bindings = [
        {"package_id": package.manifest.package_id,
         "package_version": package.manifest.package_version,
         "package_digest": package.manifest.package_digest,
         "handler_ref": tool.handler_ref, "host_operation": tool.host_operation,
         "max_result_bytes": tool.max_result_bytes}
        for package in packages for tool in sorted(package.manifest.tools,
            key=lambda tool: tool.handler_ref)
    ]
    return {"schema_version": "1.0",
        "packages": [package.model_dump(mode="json") for package in packages],
        "bindings": bindings}


def require_scoped_task_draft_loan(*, caller, loan, component_id=None):
    if component_id is None:
        owner_id, owner_scope = "beichen", _beichen_draft_scope(caller)
    else:
        owner_id, owner_scope = component_id, _component_owner_scope(caller, component_id)
    if (any(package.manifest.owner_module != owner_id
            or package.binding.permission_refs != ("permission:" + owner_scope,)
            or any(tool.host_operation != NATIVE_TASK_DRAFT_OPERATION for tool in package.manifest.tools)
            for package in loan.packages)
            or canonical_sha256({"owner_scope": owner_scope, **_prepared_payload(loan.packages)})
                   != loan.declaration_sha256):
        raise ValueError("an original scoped native Task draft loan is required")


def prepare_module_private_tools(*, caller, module_id, module_version, declaration_ref, declaration):
    """U49: native Module wrapper over the original package/profile factories."""
    if (type(caller) is not StandardTaskCallerGrant or caller.origin.origin_kind is not TaskOriginKind.MODULE
            or caller.origin.owner.owner_namespace != "desktop.module"
            or caller.producer_binding is not None or caller.remote_provenance is not None):
        raise ValueError("private preparation requires a registered native Module grant")
    original = dict(declaration)
    selector_data = original.pop("sequence_mcp", None)
    selector = None if selector_data is None else SequenceMcpTaskSelector.model_validate(selector_data, strict=True)
    skill_data = original.pop("sequence_skill", None)
    from core.shared.sequence_skill_wire import SkillMaterialPin

    skill = None if skill_data is None else SkillMaterialPin.model_validate(skill_data)
    draft = PrivateToolDeclarationDraft.model_validate_json(json.dumps(original))
    sequence_tools = [tool for package in draft.packages for tool in package.tools
                      if tool.host_operation == _SEQUENCE_OPERATION]
    if ((selector is None and sequence_tools) or (selector is not None and len(sequence_tools) != 1)):
        raise ValueError("Exactly one private tool needs the installed Sequence MCP selector")
    if selector is not None:
        from jsonschema import Draft202012Validator
        from .sequence_mcp_transport import _MAX_BYTES

        tool = sequence_tools[0]
        schema = tool.argument_schema
        Draft202012Validator.check_schema(schema)
        if (tool.timeout_ms < 5_000 or tool.timeout_ms > 190_000
                or tool.max_result_bytes > 256 * 1024 or len(json.dumps(schema).encode("utf-8")) > _MAX_BYTES):
            raise ValueError("Invalid private Sequence MCP attempt bounds")
    owner_scope = "private-tools:" + canonical_sha256({"owner": caller.origin.owner.model_dump(mode="json"),
        "caller_ref": caller.origin.caller_ref, "module_id": module_id,
        "module_version": module_version, "declaration_ref": declaration_ref})
    packages = tuple(_prepare_package(package, component_id=module_id, owner_scope=owner_scope)
        for package in sorted(draft.packages, key=lambda package: package.package_id))
    bindings = [{"package_id": package.manifest.package_id, "package_version": package.manifest.package_version,
        "package_digest": package.manifest.package_digest, "handler_ref": tool.handler_ref,
        "host_operation": tool.host_operation, "max_result_bytes": tool.max_result_bytes}
        for package in packages for tool in sorted(package.manifest.tools, key=lambda tool: tool.handler_ref)]
    payload = {"schema_version": "1.0", "packages": [package.model_dump(mode="json") for package in packages], "bindings": bindings}
    digest_material = {"owner_scope": owner_scope, **payload}
    if selector is not None:
        digest_material["sequence_mcp"] = selector.model_dump(mode="json")
    if skill is not None:
        digest_material["sequence_skill"] = skill.model_dump(mode="json")
    return PreparedPrivateToolDeclaration.model_validate_json(json.dumps({**payload,
        "declaration_sha256": canonical_sha256(digest_material)}))


def _prepare_package(draft, *, component_id, owner_scope):
    # Reuse the original manifest bytes/digest contract, not a second encoder.
    candidate = ToolPackageManifest.model_construct(
        package_id=draft.package_id, package_version=draft.package_version,
        package_digest="0" * 64, owner_module=component_id, tools=list(draft.tools))
    manifest = ToolPackageManifest.model_validate({
        **candidate.model_dump(mode="json"), "package_digest": tool_package_digest(candidate)})
    suffix = canonical_sha256([owner_scope, manifest.package_id,
        manifest.package_version, manifest.package_digest])
    binding = ToolPackageRuntimeBinding.create(
        binding_ref="binding:private-tools:" + suffix,
        package_id=manifest.package_id, package_version=manifest.package_version,
        package_digest=manifest.package_digest,
        host_authority_ref="host:private-tools.native-json.v1",
        permission_authority_ref="permission:private-tools.native-caller.v1",
        permission_refs=("permission:" + owner_scope,),
        authorization_policy_ref="policy:private-tools.original-caller.v1",
        sandbox_policy_ref="policy:private-tools.standard-tools-only.v1",
        network_policy_ref="policy:private-tools.existing-caller-grants.v1",
        credential_authority_ref=None, managed_asset_refs=(),
        handler_bindings=tuple(ToolPackageRuntimeHandlerBinding(
            handler_ref=tool.handler_ref, host_operation=tool.host_operation)
            for tool in sorted(manifest.tools, key=lambda tool: tool.handler_ref)),
        v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True,
        measured_usage=True, measurement_provenance=True,
        delivery_profile="json_only", canonical_binary_ingest=False,
        artifact_commit_ack=False, caller_identity_binding=True, checked_at_unix_ms=0,
    )
    descriptors = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())
    reservations = {item.handler_ref: item.reservation for item in draft.reservations}
    profiles = tuple(ToolAttemptReservationProfile.create(
        profile_ref="profile:private-tools:" + canonical_sha256([suffix,
            descriptor.origin.package_handler_ref]),
        descriptor_ref=descriptor.descriptor_ref, descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref, rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref, timeout_ms=descriptor.timeout_ms,
        reservation=BudgetLimitVector.from_overrides(
            **reservations[descriptor.origin.package_handler_ref]),
    ) for descriptor in descriptors)
    by_descriptor = {profile.descriptor_ref: profile for profile in profiles}
    entry = ManagedToolPackageEntry(
        entry_ref="tool-package.private-tools." + suffix,
        desired_enabled=True, package_id=manifest.package_id,
        package_version=manifest.package_version, package_digest=manifest.package_digest,
        binding_ref=binding.binding_ref, binding_sha256=binding.binding_sha256,
        profile_bindings=tuple(sorted((ToolPackageProfileBinding(
            handler_ref=descriptor.origin.package_handler_ref,
            profile_ref=by_descriptor[descriptor.descriptor_ref].profile_ref,
            profile_sha256=by_descriptor[descriptor.descriptor_ref].profile_sha256,
        ) for descriptor in descriptors), key=lambda item: item.handler_ref)),
    )
    return NativeTaskPackageDeclaration(entry=entry, manifest=manifest,
        binding=binding, profiles=profiles)
