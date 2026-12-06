"""Portable material facts are separate from registration/execution authority."""
from __future__ import annotations

import json
from typing import Literal

from pydantic import Field, field_validator, model_validator

from ..contracts import AbilityProtocol, sequence_canonical_hash
from ..contracts.common import ContractModel
from .package_archive import (
    MANIFEST_NAME, MAX_FILE_BYTES, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES,
    hash_bytes, material_path, reject_secret_material, validate_member_set,
)
from .package_protocols import PackageProtocolDeclaration, PackageProtocolMapping, build_mappings, definition_closure
from .package_owned_materials import OwnedMaterialMapping, verify_owned_materials


class PackageRequirement(ContractModel):
    requirement_id: str = Field(min_length=1, max_length=512)
    kind: Literal["external_service", "runtime_program", "owner_runtime", "secret", "nonportable"]
    reason: str = Field(min_length=1, max_length=1024)


class PackageReference(ContractModel):
    kind: str = Field(min_length=1, max_length=32)
    ref_id: str = Field(min_length=1, max_length=512)
    paths: list[str] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    requirements: list[PackageRequirement] = Field(default_factory=list, max_length=128)

    @field_validator("paths")
    @classmethod
    def check_paths(cls, value: list[str]) -> list[str]:
        validate_member_set(value)
        return sorted(value)


class PackageMember(ContractModel):
    path: str
    size_bytes: int = Field(ge=0, le=MAX_FILE_BYTES)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @field_validator("path")
    @classmethod
    def check_path(cls, value: str) -> str:
        return material_path(value)


class PortableManifest(ContractModel):
    manifest_version: Literal[1, 2, 3] = 2
    protocol_id: str
    protocol_version: str
    definition_package_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    members: list[PackageMember] = Field(max_length=MAX_PACKAGE_FILES)
    references: list[PackageReference] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    nested_protocols: list[PackageProtocolMapping] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    owned_materials: list[OwnedMaterialMapping] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    required_paths: list[str] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    missing_materials: list[str] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    requirements: list[PackageRequirement] = Field(default_factory=list, max_length=128)
    carried_materials_complete: bool
    runtime_dependencies_verified: Literal[False] = False
    import_state: Literal["inert"] = "inert"
    manifest_hash: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def check_manifest(self) -> "PortableManifest":
        paths = [item.path for item in self.members]
        validate_member_set(paths)
        validate_member_set(self.required_paths)
        if paths != sorted(paths) or MANIFEST_NAME in paths:
            raise ValueError("Manifest members must be ordered and cannot include the manifest itself")
        if sum(item.size_bytes for item in self.members) > MAX_PACKAGE_BYTES:
            raise ValueError("Portable package expanded byte budget exceeded")
        refs = [(item.kind, item.ref_id) for item in self.references]
        if refs != sorted(set(refs)):
            raise ValueError("Reference mappings must be unique and ordered")
        excluded = {"manifest_hash"}
        if self.manifest_version < 3:
            if self.owned_materials:
                raise ValueError("Legacy manifests cannot claim owned node snapshots")
            excluded.add("owned_materials")
        if self.manifest_version == 1:
            if self.nested_protocols:
                raise ValueError("Version 1 cannot claim subdefinition mappings")
            excluded.add("nested_protocols")
        if self.manifest_hash != sequence_canonical_hash(self.model_dump(mode="json", exclude=excluded)):
            raise ValueError("Portable manifest hash mismatch")
        return self


def protocol_refs(protocol: AbilityProtocol) -> set[tuple[str, str]]:
    return {(ref.kind.value, ref.ref_id) for ref in protocol.interface_refs()} | {
        (node.interface_ref.kind.value, node.interface_ref.ref_id)
        for node in protocol.nodes if node.interface_ref is not None
    }


def missing_materials(protocol: AbilityProtocol, files: dict[str, bytes], references: list[PackageReference], required_paths: list[str], nested_protocols: list[PackageProtocolMapping], owned_materials: list[OwnedMaterialMapping] | None = None) -> list[str]:
    definitions, nested_gaps = definition_closure(protocol, files, nested_protocols)
    paths = set(files)
    declared_refs = {key for definition in definitions for key in protocol_refs(definition)}
    mapped = {(item.kind, item.ref_id): item for item in references}
    if set(mapped) - declared_refs:
        raise ValueError("Material mappings contain undeclared protocol references")
    missing = (set(required_paths) - paths) | nested_gaps
    if owned_materials is not None:
        definition_paths = {"protocol.json"} | {item.definition_path for item in nested_protocols}
        missing |= verify_owned_materials(protocol, files, owned_materials, definition_paths)
    for key in declared_refs:
        binding = mapped.get(key)
        if binding is None or not (binding.paths or binding.requirements):
            missing.add(f"reference:{key[0]}:{key[1]}")
        else:
            missing.update(set(binding.paths) - paths)
    return sorted(missing)


def make_manifest(protocol: AbilityProtocol, definition_hash: str, files: dict[str, bytes], *, references: list[PackageReference], required_paths: list[str], requirements: list[PackageRequirement], nested_protocols: list[PackageProtocolDeclaration], owned_materials: list[OwnedMaterialMapping] | None = None) -> PortableManifest:
    validate_member_set(list(files))
    validate_member_set(required_paths)
    for name in files:
        reject_secret_material(name)
    _check_structured_material(files)
    mappings = build_mappings(protocol, files, nested_protocols)
    captures = None if owned_materials is None else sorted(owned_materials, key=lambda item: (item.parent_definition_path, item.node_id))
    missing = missing_materials(protocol, files, references, required_paths, mappings, captures)
    body = {
        "schema_version": "1.0", "manifest_version": 2 if captures is None else 3, "protocol_id": protocol.protocol_id,
        "protocol_version": protocol.version, "definition_package_hash": definition_hash,
        "members": [PackageMember(path=name, size_bytes=len(value), sha256=hash_bytes(value)).model_dump(mode="json") for name, value in sorted(files.items())],
        "references": [item.model_dump(mode="json") for item in sorted(references, key=lambda item: (item.kind, item.ref_id))],
        "nested_protocols": [item.model_dump(mode="json") for item in mappings],
        "required_paths": sorted(required_paths), "missing_materials": missing,
        "requirements": [item.model_dump(mode="json") for item in requirements],
        "carried_materials_complete": not missing, "runtime_dependencies_verified": False,
        "import_state": "inert",
    }
    if captures is not None:
        body["owned_materials"] = [item.model_dump(mode="json") for item in captures]
    return PortableManifest.model_validate({**body, "manifest_hash": sequence_canonical_hash(body)})


def verify_manifest(files: dict[str, bytes], protocol: AbilityProtocol, definition_hash: str) -> PortableManifest:
    manifest = PortableManifest.model_validate_json(files[MANIFEST_NAME])
    declared = {item.path: item for item in manifest.members}
    if (manifest.protocol_id != protocol.protocol_id or manifest.protocol_version != protocol.version
            or manifest.definition_package_hash != definition_hash
            or set(files) != set(declared) | {MANIFEST_NAME}):
        raise ValueError("Portable package identity/member set mismatch")
    for name, member in declared.items():
        reject_secret_material(name)
        if len(files[name]) != member.size_bytes or hash_bytes(files[name]) != member.sha256:
            raise ValueError("Portable material hash/length mismatch")
    _check_structured_material(files)
    expected = missing_materials(protocol, files, manifest.references, manifest.required_paths, manifest.nested_protocols,
        manifest.owned_materials if manifest.manifest_version >= 3 else None)
    if expected != manifest.missing_materials or manifest.carried_materials_complete != (not expected):
        raise ValueError("Portable material completeness claim is inconsistent")
    return manifest


def manifest_bytes(manifest: PortableManifest) -> bytes:
    excluded = {"nested_protocols"} if manifest.manifest_version == 1 else set()
    if manifest.manifest_version < 3:
        excluded.add("owned_materials")
    content = (json.dumps(manifest.model_dump(mode="json", exclude=excluded), ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    if len(content) > MAX_FILE_BYTES or len(content) + sum(item.size_bytes for item in manifest.members) > MAX_PACKAGE_BYTES:
        raise ValueError("Portable manifest/expanded package byte budget exceeded")
    return content


def _check_structured_material(files: dict[str, bytes]) -> None:
    from .package_materials import reject_secret_fields
    for name, content in files.items():
        if name.endswith(".json") and name != MANIFEST_NAME:
            try:
                document = json.loads(content)
            except (ValueError, UnicodeError):
                continue
            reject_secret_fields(document)
