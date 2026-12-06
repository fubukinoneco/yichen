"""Portable operations of the original PackageStore, outside autoload roots."""
from __future__ import annotations

import os
import shutil
import tempfile
from pathlib import Path
from typing import Any

from ..contracts import AbilityProtocol
from .package_archive import MANIFEST_NAME, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES, archive_bytes, read_archive, read_owned_file, validate_member_set
from .package_manifest import PackageReference, PackageRequirement, PortableManifest, make_manifest, manifest_bytes, verify_manifest
from .package_protocols import PackageProtocolDeclaration
from .package_owned_materials import OwnedMaterialMapping


def candidate_path(store: Any, candidate_id: str) -> Path:
    if (not isinstance(candidate_id, str) or not candidate_id or len(candidate_id) > 256
            or candidate_id.startswith(".") or "/" in candidate_id or "\\" in candidate_id
            or ":" in candidate_id or candidate_id != Path(candidate_id).name):
        raise ValueError("Use the exact managed candidate_id, not a path")
    path = store.root / candidate_id
    if path.is_symlink() or path.resolve().parent != store.root.resolve():
        raise ValueError("Candidate is outside the original package store")
    return path


def directory_files(directory: Path) -> dict[str, bytes]:
    if not directory.is_dir() or directory.is_symlink():
        raise ValueError("Package candidate directory is unavailable")
    files: dict[str, bytes] = {}
    total = 0
    for root, directories, names in os.walk(directory, followlinks=False):
        for name in directories:
            info = (Path(root) / name).lstat()
            if (Path(root) / name).is_symlink() or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("Linked package directories are forbidden")
        for name in names:
            path = Path(root) / name
            files[path.relative_to(directory).as_posix()] = read_owned_file(path)
            total += len(files[path.relative_to(directory).as_posix()])
            if len(files) > MAX_PACKAGE_FILES or total > MAX_PACKAGE_BYTES:
                raise ValueError("Package directory exceeds the original entry/byte budget")
    validate_member_set(list(files))
    return files


def _cleanup_staging(store: Any, staging: Path) -> None:
    if staging.exists():
        staging.resolve().relative_to(store.root.resolve())
        if not staging.name.startswith(".portable-"):
            raise ValueError("Invalid package staging cleanup target")
        shutil.rmtree(staging)


def verify_directory(directory: Path, protocol: AbilityProtocol, definition_hash: str) -> PortableManifest:
    return verify_manifest(directory_files(directory), protocol, definition_hash)


def _commit(store: Any, staging: Path, manifest: PortableManifest) -> Path:
    identifier = f"portable_{manifest.manifest_hash}"
    target = candidate_path(store, identifier)
    if target.exists():
        existing = directory_files(target)
        if existing != directory_files(staging):
            raise ValueError("Immutable package candidate identity conflict")
        return target
    try:
        os.rename(staging, target)
    except FileExistsError:
        if directory_files(target) != directory_files(staging):
            raise ValueError("Concurrent package candidate identity conflict")
    return target


def save_portable(store: Any, protocol: AbilityProtocol, *, materials: dict[str, bytes], references: list[PackageReference], required_paths: list[str], requirements: list[PackageRequirement], nested_protocols: list[PackageProtocolDeclaration] | None = None, owned_materials: list[OwnedMaterialMapping] | None = None) -> tuple[PortableManifest, Path]:
    from .package import _write_package_directory

    if any(not path.startswith("materials/") for path in materials):
        raise ValueError("Portable material must be beneath materials/, not an owner/trust file")
    store.root.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".portable-", dir=store.root))
    try:
        package = store.builder.build(protocol)
        _write_package_directory(staging, protocol=protocol, package=package)
        files = {**directory_files(staging), **materials}
        manifest = make_manifest(protocol, package.package_hash, files, references=references, required_paths=required_paths, requirements=requirements, nested_protocols=nested_protocols or [], owned_materials=owned_materials)
        files[MANIFEST_NAME] = manifest_bytes(manifest)
        validate_member_set(list(files))
        for name, content in files.items():
            path = staging / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        verify_directory(staging, protocol, package.package_hash)
        return manifest, _commit(store, staging, manifest)
    finally:
        _cleanup_staging(store, staging)


def import_portable(store: Any, data: bytes) -> tuple[PortableManifest, Path]:
    from .package import _load_candidate

    files = read_archive(data)
    if any(name in files for name in ("published_manifest.json", ".published_manifest.json.tmp")):
        raise ValueError("Import cannot carry publication authority; export an inert standard package")
    store.root.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".portable-import-", dir=store.root))
    try:
        for name, content in files.items():
            path = staging / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        protocol, package, _ = _load_candidate(staging)
        if MANIFEST_NAME in files:
            manifest = verify_manifest(files, protocol, package.package_hash)
        else:
            # Legacy definition packages stay readable, but unresolved refs
            # are explicit; the importer never guesses a missing dependency.
            manifest = make_manifest(protocol, package.package_hash, files, references=[], required_paths=[], requirements=[], nested_protocols=[])
            (staging / MANIFEST_NAME).write_bytes(manifest_bytes(manifest))
        if manifest.owned_materials:
            from ..capabilities.tool_package_storage import _save_files

            for root in sorted({item.material_root for item in manifest.owned_materials}):
                prefix = root + "/"
                owned = {name[len(prefix):]: content for name, content in files.items() if name.startswith(prefix)}
                if owned:
                    # These are candidate bytes, never registrations, deployments
                    # or installed environment dependencies.
                    _save_files(store, owned)
        return manifest, _commit(store, staging, manifest)
    finally:
        _cleanup_staging(store, staging)


def export_candidate(store: Any, candidate_id: str, output_root: Path) -> tuple[PortableManifest, Path]:
    from .package import _load_candidate

    candidate = candidate_path(store, candidate_id)
    protocol, package, _ = _load_candidate(candidate)
    files = directory_files(candidate)
    files.pop("published_manifest.json", None)
    if MANIFEST_NAME in files:
        manifest = verify_manifest(files, protocol, package.package_hash)
    else:
        manifest = make_manifest(protocol, package.package_hash, files, references=[], required_paths=[], requirements=[], nested_protocols=[])
        files[MANIFEST_NAME] = manifest_bytes(manifest)
    # Fixed timestamps, ordering and permissions give restart-stable ZIP bytes.
    data = archive_bytes(files)
    output_root.mkdir(parents=True, exist_ok=True)
    target = output_root / f"{manifest.manifest_hash}.zip"
    if target.exists():
        if read_owned_file(target, max_bytes=MAX_PACKAGE_BYTES) != data:
            raise ValueError("Immutable exported artifact hash conflict")
        return manifest, target
    descriptor, name = tempfile.mkstemp(prefix=".portable-export-", dir=output_root)
    os.close(descriptor)
    temporary = Path(name)
    try:
        temporary.write_bytes(data)
        os.replace(temporary, target)
    finally:
        temporary.unlink(missing_ok=True)
    return manifest, target


def summary(manifest: PortableManifest, candidate_id: str) -> dict[str, Any]:
    ref_requirements = [item for item in manifest.references if item.requirements]
    return {
        "candidate_id": candidate_id, "protocol_id": manifest.protocol_id,
        "version": manifest.protocol_version, "manifest_hash": manifest.manifest_hash,
        "definition_package_hash": manifest.definition_package_hash,
        "state": "imported", "registered": False, "execution_allowed": False,
        "carried_materials_complete": manifest.carried_materials_complete,
        "runtime_dependencies_verified": False, "file_count": len(manifest.members),
        "nested_protocol_mapping_count": len(manifest.nested_protocols),
        "owned_material_mapping_count": len(manifest.owned_materials),
        "owned_material_candidate_ids": sorted({item.candidate_id for item in manifest.owned_materials})[:32],
        "owned_material_candidate_ids_truncated": len({item.candidate_id for item in manifest.owned_materials}) > 32,
        "size_bytes": sum(member.size_bytes for member in manifest.members),
        "missing_materials": manifest.missing_materials[:32], "missing_material_count": len(manifest.missing_materials),
        "missing_materials_truncated": len(manifest.missing_materials) > 32,
        "requirements": [item.model_dump(mode="json") for item in manifest.requirements[:8]],
        "requirement_count": len(manifest.requirements), "requirements_truncated": len(manifest.requirements) > 8,
        "reference_requirements": [{"kind": item.kind, "ref_id": item.ref_id, "requirement_count": len(item.requirements),
                                    "requirement_ids": [requirement.requirement_id for requirement in item.requirements[:8]]}
                                   for item in ref_requirements[:8]],
        "reference_requirement_count": len(ref_requirements), "reference_requirements_truncated": len(ref_requirements) > 8,
        "full_details_in_portable_manifest": True,
    }
