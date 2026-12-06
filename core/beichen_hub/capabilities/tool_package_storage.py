"""The original package store's explicit inert tool-package kind."""
from __future__ import annotations

import json
import os
import tempfile
from pathlib import Path
from typing import Any

from ..contracts import canonical_json_hash
from ..sequence_protocol.package_archive import (
    MAX_FILE_BYTES, MAX_PACKAGE_BYTES, archive_bytes, hash_bytes, read_archive,
    read_owned_file, reject_secret_material, validate_member_set,
)
from ..sequence_protocol.package_manifest import PackageMember, PackageRequirement
from ..sequence_protocol.package_materials import public_definition_bytes, reject_secret_fields, text_material_input_limits
from ..sequence_protocol.package_portable import (
    _cleanup_staging, candidate_path, directory_files,
)
from .tool_package_contracts import (
    TOOL_DEFINITION_NAME, TOOL_MANIFEST_NAME,
    ToolPackageDefinition, ToolPackageManifest,
)


def _verify_files(files: dict[str, bytes]) -> tuple[ToolPackageDefinition, ToolPackageManifest]:
    if TOOL_DEFINITION_NAME not in files or TOOL_MANIFEST_NAME not in files:
        raise ValueError("Tool packages require their own tool definition and manifest")
    validate_member_set(list(files))
    if any(name not in {TOOL_DEFINITION_NAME, TOOL_MANIFEST_NAME} and not name.startswith("materials/") for name in files):
        raise ValueError("Tool imports cannot carry registration, publication or executable owner files")
    if sum(len(data) for data in files.values()) > MAX_PACKAGE_BYTES:
        raise ValueError("Tool package expanded byte budget exceeded")
    for name, data in files.items():
        reject_secret_material(name)
        if len(data) > MAX_FILE_BYTES:
            raise ValueError("Tool package member byte budget exceeded")
        if name.endswith(".json"):
            try:
                document = json.loads(data)
            except (ValueError, UnicodeError):
                continue
            reject_secret_fields(document)
    definition = ToolPackageDefinition.model_validate_json(files[TOOL_DEFINITION_NAME])
    manifest = ToolPackageManifest.model_validate_json(files[TOOL_MANIFEST_NAME])
    members = {item.path: item for item in manifest.members}
    if (manifest.package_id != definition.package_id or manifest.package_version != definition.version
            or manifest.definition_hash != canonical_json_hash(definition.model_dump(mode="json"))
            or set(files) != set(members) | {TOOL_MANIFEST_NAME}):
        raise ValueError("Tool package definition, identity or member set mismatch")
    for name, member in members.items():
        if len(files[name]) != member.size_bytes or hash_bytes(files[name]) != member.sha256:
            raise ValueError("Tool package member hash or length mismatch")
    required = set(manifest.required_paths)
    if definition.binding.material_path is not None:
        required.add(definition.binding.material_path)
    missing = sorted(required - set(files))
    if manifest.missing_materials != missing or manifest.content_complete != (not missing):
        raise ValueError("Tool package material completeness claim is inconsistent")
    return definition, manifest


def _manifest_bytes(manifest: ToolPackageManifest) -> bytes:
    data = public_definition_bytes(manifest.model_dump(mode="json"))
    if len(data) > MAX_FILE_BYTES:
        raise ValueError("Tool manifest exceeds its byte budget")
    return data


def _save_files(store: Any, files: dict[str, bytes]) -> tuple[ToolPackageManifest, Path]:
    _, manifest = _verify_files(files)
    store.root.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".portable-tool-", dir=store.root))
    try:
        for name, data in files.items():
            target = staging / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        _verify_files(directory_files(staging))
        target = candidate_path(store, f"tool_{manifest.manifest_hash}")
        if target.exists():
            if directory_files(target) != files:
                raise ValueError("Immutable tool candidate identity conflict")
            return manifest, target
        try:
            os.rename(staging, target)
        except FileExistsError:
            if directory_files(target) != files:
                raise ValueError("Concurrent immutable tool candidate identity conflict")
        return manifest, target
    finally:
        _cleanup_staging(store, staging)


def build_tool_candidate(
    definition: ToolPackageDefinition, *, materials: dict[str, bytes],
    required_paths: list[str] | None = None, requirements: list[PackageRequirement] | None = None,
) -> tuple[ToolPackageManifest, dict[str, bytes]]:
    if any(not name.startswith("materials/") for name in materials):
        raise ValueError("Owned tool material must be beneath materials/")
    files = {TOOL_DEFINITION_NAME: public_definition_bytes(definition.model_dump(mode="json")), **materials}
    required = set(required_paths or [])
    if definition.binding.material_path is not None:
        required.add(definition.binding.material_path)
    validate_member_set(sorted(required))
    missing = sorted(required - set(files))
    body = {
        "schema_version": "1.0", "package_kind": "tool_package", "manifest_version": 1,
        "package_id": definition.package_id, "package_version": definition.version,
        "definition_path": TOOL_DEFINITION_NAME,
        "definition_hash": canonical_json_hash(definition.model_dump(mode="json")),
        "members": [PackageMember(path=name, size_bytes=len(data), sha256=hash_bytes(data)).model_dump(mode="json")
                    for name, data in sorted(files.items())],
        "required_paths": sorted(required), "missing_materials": missing,
        "requirements": [item.model_dump(mode="json") for item in requirements or []],
        "content_complete": not missing, "runtime_dependencies_verified": False, "import_state": "inert",
    }
    manifest = ToolPackageManifest.model_validate({**body, "manifest_hash": canonical_json_hash(body)})
    files[TOOL_MANIFEST_NAME] = _manifest_bytes(manifest)
    return manifest, files


def save_tool_candidate(
    store: Any, definition: ToolPackageDefinition, *, materials: dict[str, bytes],
    required_paths: list[str] | None = None, requirements: list[PackageRequirement] | None = None,
) -> tuple[ToolPackageManifest, Path]:
    _, files = build_tool_candidate(definition, materials=materials,
                                    required_paths=required_paths, requirements=requirements)
    return _save_files(store, files)


def load_tool_candidate(store: Any, candidate_id: str) -> tuple[ToolPackageDefinition, ToolPackageManifest, dict[str, bytes]]:
    files = directory_files(candidate_path(store, candidate_id))
    definition, manifest = _verify_files(files)
    if candidate_id != f"tool_{manifest.manifest_hash}":
        raise ValueError("The tool candidate ID does not match its immutable manifest")
    return definition, manifest, files


def inspect_tool_candidate(store: Any, candidate_id: str) -> ToolPackageManifest:
    return load_tool_candidate(store, candidate_id)[1]


def import_tool_package_zip(store: Any, data: bytes) -> tuple[ToolPackageManifest, Path]:
    files = read_archive(data)
    if TOOL_DEFINITION_NAME in files or TOOL_MANIFEST_NAME in files:
        return _save_files(store, files)
    from ..sequence_protocol.standard_skill_package import from_standard_skill_archive

    definition, materials = from_standard_skill_archive(files)
    return save_tool_candidate(store, definition, materials=materials, required_paths=list(materials))


def export_tool_candidate_zip(store: Any, candidate_id: str, output_root: Path) -> tuple[ToolPackageManifest, Path]:
    _, manifest, files = load_tool_candidate(store, candidate_id)
    data = archive_bytes(files)
    output_root.mkdir(parents=True, exist_ok=True)
    target = output_root / f"{manifest.manifest_hash}.zip"
    if target.exists():
        if read_owned_file(target, max_bytes=MAX_PACKAGE_BYTES) != data:
            raise ValueError("Immutable exported tool artifact conflict")
        return manifest, target
    descriptor, name = tempfile.mkstemp(prefix=".tool-export-", dir=output_root)
    os.close(descriptor)
    temporary = Path(name)
    try:
        temporary.write_bytes(data)
        os.replace(temporary, target)
    finally:
        temporary.unlink(missing_ok=True)
    return manifest, target


def tool_candidate_summary(manifest: ToolPackageManifest, candidate_id: str) -> dict[str, Any]:
    return {
        "candidate_id": candidate_id, "package_id": manifest.package_id,
        "version": manifest.package_version, "manifest_hash": manifest.manifest_hash,
        "definition_hash": manifest.definition_hash, "state": "candidate", "registered": False,
        "content_complete": manifest.content_complete, "references_resolved": False,
        "owner_available": False, "execution_admissible": False, "catalog_loaded": False,
        "runtime_dependencies_verified": False, "import_state": "inert",
        "file_count": len(manifest.members), "size_bytes": sum(item.size_bytes for item in manifest.members),
        "missing_materials": manifest.missing_materials[:32], "missing_material_count": len(manifest.missing_materials),
        "requirements": [item.model_dump(mode="json") for item in manifest.requirements],
        "text_material_input_limits": text_material_input_limits(),
    }
