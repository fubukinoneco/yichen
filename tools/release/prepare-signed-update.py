"""Prepare a full installer archive or a framework-only online archive; never uploads."""
from __future__ import annotations

import argparse
from collections.abc import Sequence
from contextlib import ExitStack
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
from typing import BinaryIO
import zipfile

ROOT = Path(__file__).resolve().parents[2]
if __name__ == "__main__":
    if sys.flags.safe_path:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    sys.path.insert(0, str(ROOT))

from verify_internal_maintenance import verify_candidate_receipt
from release_archive_io import VolumeReader, open_asset
from release_source_inputs import private_release_member
from tools.release.builtin_model_assets import local_sealed_model_rows, split_version
from tools.release.formal_upgrade_policy import load_policy, targets as is_formal_target
from tools.release.furnace_release_assets import (
    FURNACE_ROOT, MODEL_PATH, QWEN_NOTICE_DEST, REVIEWER_IDS, canonical_reviewer, foreign_reviewer_asset,
    SOURCE_SNAPSHOT, assert_openmp_locks, assert_openmp_snapshot, openmp_companions, openmp_notices, openmp_pin, qwen_notice_locks, under,
    uses_llvm_openmp,
)
from tools.release.windows_command_sandbox_assets import admit_sealed_catalog, bundles_commands_in_release, local_only_command_payload
from tools.release.windows_powershell_assets import admit_sealed_catalog as admit_powershell_catalog
from tools.release.windows_release_policy import requires_bundled_powershell, uses_bundled_windows_delivery

MAX_ASSET = 2 * 1024**3 - 1
VOLUME_SIZE = 2000 * 1024**2
CATALOG = "dependency-catalog.json"
MANIFEST = "yichen-release-manifest.json"
LOCK = "runtime/maintenance/dependencies.json"
INSTALLER_DESCRIPTOR = "installer-program.json"
INSTALLER_KIND = "installer_whole_program_archive"
ARCHIVE_VERIFICATION = "installer-program-verification.json"
MAX_DESCRIPTOR_BYTES = 256 * 1024
MAX_CATALOG_BYTES = 16 * 1024**2
MAX_MANIFEST_BYTES = 128 * 1024**2
HEX = re.compile(r"[0-9a-f]{64}\Z")
MAINTENANCE_ENTRYPOINTS = ("maintenance.ps1", "update.bat")
LEGACY_DEPENDENCY_ENTRYPOINTS = ("check-deps.bat", "update-deps.bat")
# v0.2.4 was a manual Setup delivery. Other 0.2.4 builds are local rehearsals,
# not interchangeable with the installed public predecessor.
PUBLIC_024_BUILD = "24c7e99f7f04f3c123da7e62dec9042e96caee935023407ac2f7d89799b08b6a"
PUBLIC_024_MANIFEST = "97dfb1ef3929691d07a667fdd805b0dbdd4d805f43a3d8e1c7d7b3d0dcf0032c"
PUBLIC_025_BUILD = "35a6dd37c5d41ab72698fcd829886e2bc88ba07b43346b0f0690d49caec3b8a8"
PUBLIC_025_MANIFEST = "4f2c04b5232b7e146c24084bb46b7c80036dd8cc9ca518f1a0e43c6c5c29e51c"
OFFICIAL_IDS = ["beichen.sequence.authoring_guide", "beichen.hub.operating_guide",
                "yichen.framework.operating_guide", "beichen.data_chart.design", "beichen.media.reading"]


def plain(path: Path) -> None:
    for item in reversed((path, *path.parents)):
        try:
            info = item.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("release.links_not_supported")


def require_bundled_asset(files: dict, probe: dict) -> None:
    required_paths = set(probe.get("required_paths", []))
    locks = {entry["path"]: entry for entry in probe.get("files", [])}
    if probe.get("kind") == "locked_files" and (not locks or not required_paths.issubset(locks)):
        raise ValueError("release.required_bundled_asset_lock_missing")
    expected_paths = required_paths | locks.keys()
    if not expected_paths or not expected_paths.issubset(files):
        raise ValueError("release.required_bundled_asset_missing")
    if any(files[path].get("size_bytes") != lock["size_bytes"] or files[path].get("sha256") != lock["sha256"]
           for path, lock in locks.items()):
        raise ValueError("release.required_bundled_asset_lock_mismatch")


def admit_layout(manifest: dict, catalog: dict, *, signing: bool = False, model_rows: Sequence[dict] = (),
                 notices_and_sources: Path | None = None) -> None:
    if type(catalog.get("schema_version")) is not int or catalog["schema_version"] != 2:
        raise ValueError("release.explicit_catalog_v2_required")
    if not model_rows and manifest.get("model_assets") == "embedded" and split_version(manifest.get("version")):
        raise ValueError("release.model_split_required_for_new_embedded_candidate")
    program_files = {entry["path"]: entry for entry in manifest["program_files"]}
    files = program_files | {entry["path"]: entry for entry in model_rows}
    if any(private_release_member(path.replace("\\", "/").split("/")) for path in files):
        raise ValueError("release.private_program_member")
    if len({path.casefold() for path in files}) != len(manifest["program_files"]) + len(model_rows):
        raise ValueError("release.duplicate_sealed_program_path")
    legacy = LEGACY_DEPENDENCY_ENTRYPOINTS if any(path.casefold() in LEGACY_DEPENDENCY_ENTRYPOINTS for path in program_files) else ()
    if not all(type(program_files.get(path, {}).get("size_bytes")) is int and program_files[path]["size_bytes"] > 0
               for path in (*MAINTENANCE_ENTRYPOINTS, *legacy, LOCK, "runtime/maintenance/yichen-updater.exe")):
        raise ValueError("release.sealed_maintenance_entrypoints_required")
    artifacts = {entry["id"]: entry for entry in catalog["artifacts"]}
    if len(artifacts) != len(catalog["artifacts"]):
        raise ValueError("release.dependency_catalog_invalid")
    commands_bundled = admit_sealed_catalog(manifest, catalog, signing=signing, notices_and_sources=notices_and_sources)
    admit_powershell_catalog(manifest, catalog,
        required=signing and requires_bundled_powershell(manifest.get("version")))
    for required in ("ocr-runtime", "speech-tts", "speech-stt", "sovits-weights"):
        item = artifacts.get(required, {})
        if item.get("packaging_preference") != "must_bundle":
            raise ValueError("release.required_models_and_ocr_must_bundle")
        require_bundled_asset(program_files if required == "ocr-runtime" else files, item.get("probe", {}))
    folded = {path.casefold() for path in files}
    for path in folded:
        if "/runtime/gpt-sovits-minimal/python-runtime/" in path:
            raise ValueError("release.optional_sovits_environment_must_be_external")
    bundled_reviewer = [artifacts[identifier] for identifier in REVIEWER_IDS
                        if artifacts.get(identifier, {}).get("packaging_preference") == "must_bundle"]
    llvm_openmp = uses_llvm_openmp(manifest)
    if not bundled_reviewer:
        if llvm_openmp:
            raise ValueError("release.bundled_furnace_reviewer_inventory_invalid")
        for identifier in REVIEWER_IDS:
            item = artifacts.get(identifier, {})
            if any(entry["path"].casefold() in folded for entry in item.get("probe", {}).get("files", [])):
                raise ValueError("release.optional_llm_assets_must_be_external")
        if MODEL_PATH.casefold() in folded or any(under(path, FURNACE_ROOT + "/runtime") for path in files):
            raise ValueError("release.optional_llm_assets_must_be_external")
        return
    if ((signing and (not llvm_openmp or manifest.get("release_role") != "update"))
            or manifest.get("schema_version") != 2 or manifest.get("package_profile") != "internal"
            or manifest.get("release_channel") != "internal" or manifest.get("distribution") != "portable-release"
            or manifest.get("release_role") not in {"baseline", "update", "upgrade_probe"}
            or manifest.get("model_assets") != "embedded" or manifest.get("temporary_auth_bypass_capable") is not False
            or manifest.get("activation", {}).get("startup_protocol") != 2):
        raise ValueError("release.bundled_furnace_reviewer_requires_internal_installer")
    if len(bundled_reviewer) != len(REVIEWER_IDS) or any(foreign_reviewer_asset(path) for path in files):
        raise ValueError("release.bundled_furnace_reviewer_inventory_invalid")
    runtime, canonical = canonical_reviewer(ROOT, llvm_openmp=llvm_openmp)
    if {path for path in files if under(path, FURNACE_ROOT)} != {row["path"] for row in canonical["llama-runtime"]}:
        raise ValueError("release.bundled_furnace_reviewer_inventory_invalid")
    if llvm_openmp:
        assert_openmp_locks(ROOT, files)
        canonical["llama-runtime"].extend(openmp_companions(ROOT))
    for item in bundled_reviewer:
        probe = item.get("probe", {})
        rows = canonical[item["id"]]
        if (item.get("startup_required") is not False or probe.get("kind") != "locked_files"
                or probe.get("files") != rows or probe.get("required_paths") != [row["path"] for row in rows]):
            raise ValueError("release.bundled_furnace_reviewer_lock_invalid")
        require_bundled_asset(files, probe)
    if split_version(manifest.get("version")):
        projected = [row for path, row in program_files.items() if under(path, QWEN_NOTICE_DEST)]
        notices = qwen_notice_locks()
        if llvm_openmp:
            notices += openmp_notices(ROOT)
            pin = openmp_pin(ROOT)
            llama = artifacts["llama-runtime"]
            if (llama.get("license") != f"MIT AND ({pin['license']})" or llama.get("archive_sha256") is not None
                    or llama.get("compressed_size_bytes") is not None
                    or llama.get("source_urls") != [runtime["runtime"]["archive"]["url"], pin["installer"]["url"], pin["license_source"]["url"]]):
                raise ValueError("release.furnace_openmp_catalog_provenance_required")
        if (any(type(row.get("size_bytes")) is not int for row in projected)
                or sorted(projected, key=lambda row: row["path"]) != sorted(notices, key=lambda row: row["path"])):
            raise ValueError("release.qwen_notices_not_sealed")
    if bundles_commands_in_release(manifest) and not commands_bundled:
        raise ValueError("release.command_sandbox_catalog_lock_missing")


def read_bounded(path: Path, limit: int) -> bytes:
    plain(path)
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= limit:
        raise ValueError("release.ordinary_bounded_layout_input_required")
    with path.open("rb") as stream:
        raw = stream.read(info.st_size + 1)
    if len(raw) != info.st_size:
        raise ValueError("release.layout_input_changed")
    return raw


def _unique_pairs(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ValueError("release.duplicate_json_key")
        result[name] = value
    return result


def _sealed_layout(candidate: Path, *, signing: bool = False,
                   notices_and_sources: Path | None = None) -> tuple[dict, bytes, list[dict]]:
    raw_manifest = read_bounded(candidate / MANIFEST, MAX_MANIFEST_BYTES)
    manifest = json.loads(raw_manifest, object_pairs_hook=_unique_pairs)
    build_id = manifest.get("build_id")
    if (type(manifest.get("schema_version")) is not int or manifest["schema_version"] != 2
            or manifest.get("temporary_auth_bypass_capable") is not False
            or manifest.get("package_profile") not in ("test", "internal")
            or not isinstance(build_id, str) or not HEX.fullmatch(build_id)):
        raise ValueError("release.sealed_candidate_required")
    protocol = manifest.get("activation", {}).get("startup_protocol")
    if type(protocol) is not int or protocol != 2:
        raise ValueError("release.short_slot_startup_protocol_required")
    bound = [entry for entry in manifest["program_files"] if entry["path"] == CATALOG]
    if len(bound) != 1:
        raise ValueError("release.dependency_catalog_not_sealed")
    raw = read_bounded(candidate / CATALOG, MAX_CATALOG_BYTES)
    if bound[0].get("size_bytes") != len(raw) or bound[0].get("sha256") != hashlib.sha256(raw).hexdigest():
        raise ValueError("release.dependency_catalog_seal_mismatch")
    model_rows = local_sealed_model_rows(candidate, manifest)
    admit_layout(manifest, json.loads(raw, object_pairs_hook=_unique_pairs), signing=signing,
                 model_rows=model_rows, notices_and_sources=notices_and_sources)
    if uses_llvm_openmp(manifest):
        source_rows = [row for row in manifest["program_files"] if row["path"] == SOURCE_SNAPSHOT]
        source = read_bounded(candidate / SOURCE_SNAPSHOT, MAX_CATALOG_BYTES)
        if source_rows != [{"path": SOURCE_SNAPSHOT, "size_bytes": len(source), "sha256": hashlib.sha256(source).hexdigest()}]:
            raise ValueError("release.furnace_openmp_snapshot_not_bound")
        assert_openmp_snapshot(ROOT, json.loads(source, object_pairs_hook=_unique_pairs))
    return manifest, raw_manifest, model_rows


def check_sealed_layout(candidate: Path) -> dict:
    """Check layout metadata after the caller has verified the program inventory."""
    manifest, _, _ = _sealed_layout(candidate.absolute())
    return {"status": "sealed_catalog_layout_admitted", "schema_version": 2, "build_id": manifest["build_id"]}


def setup_only(manifest: dict) -> bool:
    # This is an inbound distribution restriction, not a restriction on using
    # the exact installed program as the source of a later signed update.
    return manifest.get("version") == "0.2.6"


def _validated_sources(manifest: dict, requested: list[str] | None = None) -> list[str]:
    activation = manifest.get("activation")
    target = manifest["build_id"]
    if not isinstance(activation, dict) or type(activation.get("startup_protocol")) is not int or activation["startup_protocol"] != 2:
        raise ValueError("release.short_slot_startup_protocol_required")

    def checked(values, error: str) -> list[str]:
        if (not isinstance(values, list) or len(values) > 100
                or any(not isinstance(value, str) or not HEX.fullmatch(value) or value == target for value in values)
                or len(set(values)) != len(values)):
            raise ValueError(error)
        return list(values)

    validated = checked(activation.get("validated_from_build_ids"), "release.validated_source_build_ids_invalid")
    if setup_only(manifest) and (manifest.get("release_role") != "update"
                                 or set(validated) != {PUBLIC_024_BUILD, PUBLIC_025_BUILD}):
        raise ValueError("release.026_exact_q1_and_a25_sources_required")
    sources = validated if requested is None else checked(requested, "release.online_source_build_ids_invalid")
    if not set(sources).issubset(validated):
        raise ValueError("release.online_sources_not_validated")
    return sources


def select_online_sources(manifest: dict, requested: list[str] | None = None) -> list[str]:
    """An empty list is still a machine-readable offer, not a local-only package."""
    if setup_only(manifest):
        raise ValueError("release.026_local_setup_only")
    return _validated_sources(manifest, requested)


def require_local_setup(manifest: dict, model_rows: Sequence[dict]) -> None:
    if not setup_only(manifest):
        return
    _validated_sources(manifest)
    if (not model_rows or manifest.get("package_profile") != "internal"
            or manifest.get("release_channel") != "internal" or manifest.get("temporary_auth_bypass_capable") is not False):
        raise ValueError("release.026_complete_setup_required")


def reject_online_controls(folder: Path) -> None:
    if any(child.name.casefold().startswith(("update.", "update-delta.", "delta-")) for child in folder.iterdir()):
        raise ValueError("release.026_local_setup_only")


def exact_online_source_digest(path: Path, target: dict, sources: list[str]) -> str:
    raw = read_bounded(path, MAX_MANIFEST_BYTES)
    return _bind_online_source(raw, target, sources)[1]


def rolling_successor(target: dict) -> bool:
    """Neither a caller-supplied empty edge list nor a new build ID opts out of readback."""
    version = target.get("version")
    return uses_bundled_windows_delivery(version) and tuple(map(int, version.split("."))) >= (0, 2, 6)


def public_reader_digests(root: Path, candidate: Path, target: dict, target_sha: str, readers: dict | None) -> dict[str, str]:
    """Both signed control files require the same sealed candidate and every predecessor reader."""
    from release_upgrade_sources import verify

    if readers is None:
        raise ValueError("release.public_source_readers_required_for_signing")
    # A frozen source export may live inside the release workspace. Its
    # archived predecessors remain read-only, outside that export.
    receipt = Path(readers["path"]).absolute()
    workspace = next((parent.parent for parent in receipt.parents if parent.name == ".validation"), None)
    if workspace is None or not root.is_relative_to(workspace) or not candidate.is_relative_to(workspace):
        raise ValueError("release.public_source_readers_workspace_mismatch")
    verified, _, _, delivery = verify(workspace, {**readers, "path": str(receipt)}, target, target_sha)
    if rolling_successor(target):
        # Every Setup source must be readable; only the delivered one may be
        # offered by the single-source online protocol.
        if delivery is None or not any(source == delivery.identity for _, source in verified):
            raise ValueError("release.delivered_predecessor_unproved")
        return {delivery.identity["build_id"]: delivery.identity["manifest_sha256"]}
    return {source["build_id"]: source["manifest_sha256"] for _, source in verified}


def _bind_online_source(raw: bytes, target: dict, sources: list[str] | None) -> tuple[list[str], str]:
    if setup_only(target):
        raise ValueError("release.026_local_setup_only")
    return bind_setup_source(raw, target, sources)


def bind_setup_source(raw: bytes, target: dict, sources: list[str] | None) -> tuple[list[str], str]:
    source = json.loads(raw, object_pairs_hook=_unique_pairs)
    if sources is None and isinstance(source, dict):
        sources = _validated_sources(target, [source.get("build_id")])
    if not isinstance(source, dict) or not isinstance(sources, list) or len(sources) != 1 or source.get("build_id") != sources[0]:
        raise ValueError("release.online_source_manifest_build_mismatch")
    _validated_sources(target, sources)
    for manifest in (source, target):
        activation = manifest.get("activation")
        if (type(manifest.get("schema_version")) is not int or manifest["schema_version"] != 2
                or manifest.get("distribution") != "portable-release" or manifest.get("platform") != "windows-x86_64"
                or manifest.get("release_channel") != "internal" or manifest.get("package_profile") != "internal"
                or manifest.get("temporary_auth_bypass_capable") is not False or not isinstance(activation, dict)
                or type(activation.get("startup_protocol")) is not int or activation["startup_protocol"] != 2
                or not uses_bundled_windows_delivery(manifest.get("version"))):
            raise ValueError("release.online_source_manifest_profile_invalid")
    if (source.get("release_role") not in ("baseline", "update") or target.get("release_role") != "update"
            or tuple(map(int, source["version"].split("."))) >= tuple(map(int, target["version"].split(".")))):
        raise ValueError("release.online_source_manifest_profile_invalid")
    digest = hashlib.sha256(raw).hexdigest()
    if ((source["version"] == "0.2.4" or source["build_id"] == PUBLIC_024_BUILD)
            and (source["build_id"] != PUBLIC_024_BUILD or digest != PUBLIC_024_MANIFEST)):
        raise ValueError("release.public_024_source_mismatch")
    if ((source["version"] == "0.2.5" or source["build_id"] == PUBLIC_025_BUILD)
            and (source["build_id"] != PUBLIC_025_BUILD or digest != PUBLIC_025_MANIFEST)):
        raise ValueError("release.public_025_source_mismatch")
    return sources, digest


def _program_binding(manifest: dict, raw_manifest: bytes, model_rows: Sequence[dict] = ()) -> tuple[dict, int]:
    lock = next(entry for entry in manifest["program_files"] if entry["path"] == LOCK)
    return ({"build_id": manifest["build_id"], "version": manifest["version"],
             "manifest_sha256": hashlib.sha256(raw_manifest).hexdigest(), "dependency_lock_sha256": lock["sha256"]},
            len(raw_manifest) + sum(entry["size_bytes"] for entry in manifest["program_files"])
            + sum(entry["size_bytes"] for entry in model_rows))


def _verification_receipt(descriptor: bytes) -> dict:
    return {"schema_version": 1, "kind": "whole_program_archive_matches_seal",
            "descriptor_sha256": hashlib.sha256(descriptor).hexdigest()}


def check_installer_archive(candidate: Path, root: Path) -> dict:
    """Bind an installer to this candidate and an exact, complete volume set before compiling."""
    candidate, root = candidate.absolute(), root.absolute()
    if root.is_relative_to(candidate) or candidate.is_relative_to(root):
        raise ValueError("release.installer_archive_overlaps_candidate")
    manifest, raw_manifest, model_rows = _sealed_layout(candidate)
    if setup_only(manifest):
        require_local_setup(manifest, model_rows)
        reject_online_controls(root)
    if is_formal_target(manifest.get("version")):
        load_policy(ROOT).require_candidate(manifest)
    binding, expanded = _program_binding(manifest, raw_manifest, model_rows)
    raw = read_bounded(root / INSTALLER_DESCRIPTOR, MAX_DESCRIPTOR_BYTES)
    descriptor = json.loads(raw, object_pairs_hook=_unique_pairs)
    header = {"schema_version": 1, "kind": INSTALLER_KIND, **binding}
    if type(descriptor.get("schema_version")) is not int or {k: v for k, v in descriptor.items() if k != "program"} != header:
        raise ValueError("release.installer_archive_binding_mismatch")
    program = descriptor.get("program")
    if not isinstance(program, dict) or set(program) != {"format", "name", "size_bytes", "sha256", "expanded_size_bytes", "parts"}:
        raise ValueError("release.installer_archive_invalid")
    parts = program["parts"]
    split = program["format"] == "7zip_split_zip"
    if (program["name"] != "program.zip" or program["format"] not in {"zip", "7zip_split_zip"}
            or type(program["expanded_size_bytes"]) is not int or program["expanded_size_bytes"] != expanded
            or not 0 < expanded <= 256 * 1024**3 or type(program["size_bytes"]) is not int
            or not 0 < program["size_bytes"] <= 128 * 1024**3 or not isinstance(program["sha256"], str)
            or not HEX.fullmatch(program["sha256"])
            or not isinstance(parts, list) or not 1 <= len(parts) <= 100 or split != (len(parts) > 1)):
        raise ValueError("release.installer_archive_invalid")
    total, expected_names = 0, set()
    for index, part in enumerate(parts, 1):
        expected_name = f"program.zip.{index:03}" if split else "program.zip"
        if (not isinstance(part, dict) or set(part) != {"name", "size_bytes", "sha256"}
                or part["name"] != expected_name or type(part["size_bytes"]) is not int
                or not 0 < part["size_bytes"] <= MAX_ASSET or not isinstance(part["sha256"], str) or not HEX.fullmatch(part["sha256"])
                or not split and part["sha256"] != program["sha256"]):
            raise ValueError("release.installer_archive_volume_invalid")
        path = root / expected_name
        plain(path)
        try:
            info = path.stat()
        except FileNotFoundError as error:
            raise ValueError("release.installer_archive_volume_missing") from error
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != part["size_bytes"]:
            raise ValueError("release.installer_archive_volume_size_mismatch")
        expected_names.add(expected_name)
        total += info.st_size
    if total != program["size_bytes"] or {p.name for p in root.glob("program.zip*")} != expected_names:
        raise ValueError("release.installer_archive_volume_set_mismatch")
    receipt_path = root / ARCHIVE_VERIFICATION
    if not receipt_path.exists():
        raise ValueError("release.installer_archive_verification_required")
    receipt = json.loads(read_bounded(receipt_path, 4096), object_pairs_hook=_unique_pairs)
    proof = _verification_receipt(raw)
    if not isinstance(receipt, dict) or type(receipt.get("schema_version")) is not int or receipt != proof:
        raise ValueError("release.installer_archive_verification_mismatch")
    # This can be a later packaging process. The old receipt proves which ZIP was
    # decoded, not that the files beside Setup still contain those compressed bytes.
    combined = hashlib.sha256()
    with ExitStack() as handles:
        for part in parts:
            path = root / part["name"]
            stream = handles.enter_context(open_asset(path))
            if _hash_volume(path, stream, combined) != part:
                raise ValueError("release.installer_archive_volume_digest_mismatch")
        if combined.hexdigest() != program["sha256"]:
            raise ValueError("release.installer_archive_digest_mismatch")
    return {"status": "sealed_catalog_layout_admitted", "schema_version": 2, **binding,
            "archive_root": str(root), "descriptor_sha256": proof["descriptor_sha256"], "program": program}


def _verify_archive_members(snapshot: BinaryIO, manifest: dict, raw_manifest: bytes,
                            model_rows: Sequence[dict] = ()) -> None:
    expected = {entry["path"]: (entry["size_bytes"], entry["sha256"])
                for entry in [*manifest["program_files"], *model_rows]}
    try:
        with zipfile.ZipFile(snapshot) as archive:
            members = archive.infolist()
            if (archive.comment or MANIFEST in expected or len(members) != len(expected) + 1
                    or {member.orig_filename for member in members} != {*expected, MANIFEST}):
                raise ValueError("release.archive_member_set_mismatch")
            for member in members:
                name = member.orig_filename
                file_type = stat.S_IFMT(member.external_attr >> 16) if member.create_system == 3 else 0
                if (member.filename != name or member.is_dir() or member.flag_bits & 1 or member.comment
                        or file_type not in (0, stat.S_IFREG)
                        or member.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)):
                    raise ValueError(f"release.archive_member_not_admitted:{name}")
                size, sha256 = (len(raw_manifest), None) if name == MANIFEST else expected[name]
                if member.file_size != size:
                    raise ValueError(f"release.archive_member_size_mismatch:{name}")
                digest, length = hashlib.sha256(), 0
                with archive.open(member) as stream:
                    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                        end = length + len(chunk)
                        if end > size:
                            raise ValueError(f"release.archive_member_size_mismatch:{name}")
                        if name == MANIFEST:
                            if raw_manifest[length:end] != chunk:
                                raise ValueError("release.archive_manifest_bytes_mismatch")
                        else:
                            digest.update(chunk)
                        length = end
                if length != size:
                    raise ValueError(f"release.archive_member_size_mismatch:{name}")
                if name != MANIFEST and digest.hexdigest() != sha256:
                    raise ValueError(f"release.archive_member_hash_mismatch:{name}")
    except (zipfile.BadZipFile, EOFError) as error:
        raise ValueError("release.archive_members_unreadable") from error


def _hash_volume(path: Path, stream: BinaryIO, combined, snapshot: BinaryIO | None = None) -> dict:
    info = os.fstat(stream.fileno())
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            or not 0 < info.st_size <= MAX_ASSET):
        raise ValueError("release.asset_limit_exceeded")
    local = hashlib.sha256()
    length = 0
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        length += len(chunk)
        if length > info.st_size:
            raise ValueError("release.archive_changed")
        local.update(chunk)
        combined.update(chunk)
        if snapshot is not None and snapshot.write(chunk) != len(chunk):
            raise OSError("release.archive_snapshot_write_failed")
    after = path.stat()
    if (length != info.st_size or (after.st_dev, after.st_ino, after.st_nlink, after.st_size, after.st_mtime_ns)
            != (info.st_dev, info.st_ino, info.st_nlink, info.st_size, info.st_mtime_ns)):
        raise ValueError("release.archive_changed")
    return {"name": path.name, "size_bytes": length, "sha256": local.hexdigest()}


def _create_archive(candidate: Path, output: Path, manifest: dict, raw_manifest: bytes,
                    expanded: int, seven_zip: Path | None, model_rows: Sequence[dict] = ()) -> dict:
    paths = sorted([record["path"] for record in [*manifest["program_files"], *model_rows]] + [MANIFEST])
    archive = output / "program.zip"
    if seven_zip is None:
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, allowZip64=True, compresslevel=6) as bundle:
            for name in paths:
                path = candidate / name
                plain(path)
                bundle.write(path, name)
        if archive.stat().st_size > MAX_ASSET:
            raise ValueError("release.seven_zip_required_for_large_archive")
        parts = [archive]
    else:
        plain(seven_zip)
        # Build standard byte-split ZIP volumes directly, without compressing a second complete archive.
        subprocess.run([str(seven_zip), "a", "-tzip", "-mm=Deflate", "-mx=6", "-mcu=on", "-scsUTF-8", "-spd",
                        f"-v{VOLUME_SIZE}b", str(archive), "@" + str(_file_list(output, paths))], cwd=candidate, check=True)
        parts = sorted(output.glob("program.zip.[0-9][0-9][0-9]"))
        if not 1 <= len(parts) <= 100 or [part.name for part in parts] != [f"program.zip.{i:03}" for i in range(1, len(parts) + 1)]:
            raise ValueError("release.split_volumes_missing")
        if len(parts) == 1:
            parts[0].rename(archive)
            parts = [archive]
    combined = hashlib.sha256()
    rows, volumes = [], []
    with ExitStack() as handles:
        # Windows sharing rules exclude writers and replacement until ZIP verification
        # ends. On filesystems without that guarantee, decode a private byte snapshot.
        snapshot = None if os.name == "nt" else handles.enter_context(tempfile.TemporaryFile(mode="w+b", dir=output))
        for part in parts:
            plain(part)
            stream = handles.enter_context(open_asset(part))
            row = _hash_volume(part, stream, combined, snapshot)
            rows.append(row)
            volumes.append((stream, row["size_bytes"]))
        if snapshot is None:
            snapshot = handles.enter_context(io.BufferedReader(VolumeReader(volumes)))
        snapshot.seek(0)
        _verify_archive_members(snapshot, manifest, raw_manifest, model_rows)
    return {"format": "zip" if len(parts) == 1 else "7zip_split_zip", "name": archive.name,
            "size_bytes": sum(row["size_bytes"] for row in rows), "sha256": combined.hexdigest(),
            "expanded_size_bytes": expanded, "parts": rows}


def prepare(candidate: Path, output: Path, notice: str, risks: list[str], seven_zip: Path | None,
            signer: Path | None, key: Path | None, *, maintenance_gate_receipt: Path | None = None,
            online_sources: list[str] | None = None, online_framework: bool = False,
            online_source_manifest: Path | None = None, notices_and_sources: Path | None = None,
            public_source_readers: dict | None = None) -> dict:
    candidate = candidate.absolute()
    output = output.absolute()
    plain(candidate)
    plain(output.parent)
    if output.exists() or output == candidate or output.is_relative_to(candidate):
        raise ValueError("release.fresh_external_output_required")
    if candidate.is_relative_to(output):
        raise ValueError("release.fresh_external_output_required")
    if notices_and_sources is not None and not online_framework:
        raise ValueError("release.command_sources_require_online_framework")
    manifest, raw_manifest, model_rows = _sealed_layout(candidate,
        signing=online_framework or signer is not None or key is not None, notices_and_sources=notices_and_sources)
    local_only = setup_only(manifest)
    if local_only and (online_framework or any(value is not None for value in (
            signer, key, online_sources, online_source_manifest, public_source_readers))):
        raise ValueError("release.026_local_setup_only")
    require_local_setup(manifest, model_rows)
    if online_framework and not model_rows:
        raise ValueError("release.framework_online_archive_requires_split_models")
    if model_rows and not online_framework and (signer is not None or key is not None or online_sources is not None):
        raise ValueError("release.full_installer_not_valid_as_online_archive")
    if is_formal_target(manifest.get("version")):
        formal = load_policy(ROOT)
        formal.require_candidate(manifest)
        if online_sources is not None and online_sources != formal.online_sources:
            raise ValueError("release.formal_online_sources_mismatch")
        online_sources = formal.online_sources
    if online_framework and online_sources is None:
        # Setup predecessors are not automatically supported by their old desktop updaters.
        if uses_bundled_windows_delivery(manifest["version"]) and tuple(map(int, manifest["version"].split("."))) > (0, 2, 4):
            raise ValueError("release.explicit_online_sources_or_repair_only_required")
        online_sources = []
    sources = _validated_sources(manifest, online_sources)
    # Unsplit test archives are not public release controls.
    if signer is not None and (online_framework or manifest["package_profile"] == "internal") and rolling_successor(manifest):
        if not online_framework or len(sources) != 1:
            raise ValueError("release.public_v1_requires_one_digest_bound_online_source")
        if public_source_readers is None:
            raise ValueError("release.public_source_readers_required_for_signing")
    if online_framework and online_source_manifest is None and public_source_readers is None:
        for old_build, version in ((PUBLIC_024_BUILD, "024"), (PUBLIC_025_BUILD, "025")):
            if old_build in sources:
                raise ValueError(f"release.public_{version}_original_manifest_required")
    archive_models = [] if online_framework else model_rows
    binding, expanded = _program_binding(manifest, raw_manifest, archive_models)
    source_digest = None
    if public_source_readers is not None:
        if not online_framework or online_source_manifest is not None or len(sources) != 1:
            raise ValueError("release.public_v1_requires_one_digest_bound_online_source")
        digests = public_reader_digests(ROOT, candidate, manifest, binding["manifest_sha256"], public_source_readers)
        source_digest = digests.get(sources[0])
        if source_digest is None:
            raise ValueError("release.public_v1_missing_validated_online_source")
    if online_source_manifest is not None:
        source_path = online_source_manifest.absolute()
        if (not online_framework or source_path.is_relative_to(candidate) or source_path.is_relative_to(output)):
            raise ValueError("release.online_framework_original_source_manifest_required")
        source_digest = exact_online_source_digest(source_path, manifest, sources)
    if not notice.strip() or "\0" in notice or len(notice.encode()) > 32768 or len(risks) > 32 or any("\0" in risk or len(risk.encode()) > 4096 for risk in risks):
        raise ValueError("release.notice_invalid")
    if (signer is None) != (key is None):
        raise ValueError("release.signer_and_external_key_required")
    if key is not None:
        plain(key)
        if key.absolute().is_relative_to(candidate) or key.absolute().is_relative_to(output):
            raise ValueError("release.signing_key_must_remain_external")
    gate = None
    if manifest["package_profile"] == "internal":
        gate = verify_candidate_receipt(maintenance_gate_receipt, candidate, sealed=(manifest, binding["manifest_sha256"]))
    elif maintenance_gate_receipt is not None:
        raise ValueError("release.maintenance_gate_internal_v2_candidate_required")
    helper = candidate / "runtime/maintenance/yichen-updater.exe"
    plain(helper)
    subprocess.run([str(helper), "verify", str(candidate)], check=True)
    output.mkdir()
    program = _create_archive(candidate, output, manifest, raw_manifest, expanded, seven_zip, archive_models)
    descriptor_path = None if online_framework else output / INSTALLER_DESCRIPTOR
    if descriptor_path is not None:
        descriptor = _write_new_json(descriptor_path, {"schema_version": 1, "kind": INSTALLER_KIND, **binding, "program": program})
        _write_new_json(output / ARCHIVE_VERIFICATION, _verification_receipt(descriptor))
    note = {"schema_version": 1, "platform": "windows-x86_64", **binding, "supported_sources": sources, "notice": notice,
            "known_risks": risks, "preserve_policy": "all_user_data_and_external_dependencies",
            "user_data_changes": [], "official_provider_ids": OFFICIAL_IDS, "program": program}
    if source_digest is not None:
        note["source_manifest_sha256"] = source_digest
    assets = [str(output / part["name"]) for part in program["parts"]]
    note_path = output / "update.json"
    # An offline Setup does not need machine update controls. Do not leave
    # unsigned controls ready to sign for a local-validation-only payload.
    emit_note = not local_only and (online_framework or signer is not None or (
        not model_rows and bool(sources or online_sources is not None) and not local_only_command_payload(manifest)))
    if emit_note:
        _write_new_json(note_path, note)
        assets.append(str(note_path))
    if signer is not None:
        plain(signer)
        subprocess.run([str(signer), "-S", "-s", str(key), "-m", str(note_path),
                        "-x", str(output / "update.json.minisig")], check=True)
        signature = output / "update.json.minisig"
        if not signature.is_file() or signature.stat().st_size > 4096 or signature.stat().st_size == 0:
            raise ValueError("release.signature_missing_or_invalid")
        assets.append(str(signature))
    return {"output": str(output), "signature_created": signer is not None,
            "publishable": False, "external_publication_and_acceptance_required": True,
            "installer_descriptor": str(descriptor_path) if descriptor_path is not None else None, "assets": assets,
            **({"maintenance_gate": gate} if gate is not None else {})}


def _write_new_json(path: Path, value: dict) -> bytes:
    raw = (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    with path.open("xb") as stream:
        stream.write(raw)
    return raw


def _file_list(output: Path, paths: list[str]) -> Path:
    result = output / "archive-files.txt"
    with result.open("x", encoding="utf-8", newline="\n") as stream:
        stream.write("\n".join(paths) + "\n")
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--check-layout-only", action="store_true",
                        help="Read only: admit v2 layout metadata after program inventory verification.")
    parser.add_argument("--check-installer-archive", type=Path,
                        help="Read only: admit a v2 layout and its whole-program archive before compiling.")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--online-framework", action="store_true",
                        help="For a split candidate, write a separate framework-only archive and online note, not a Setup payload.")
    parser.add_argument("--notice")
    parser.add_argument("--risk", action="append", default=[])
    parser.add_argument("--seven-zip", type=Path)
    parser.add_argument("--minisign", type=Path)
    parser.add_argument("--secret-key", type=Path)
    parser.add_argument("--maintenance-gate-receipt", type=Path)
    parser.add_argument("--online-source-manifest", type=Path,
                        help="Read-only planning or historical packaging of one exact online source.")
    parser.add_argument("--public-source-readers", type=Path, help="Source-reader gate receipt for the sealed public successor.")
    parser.add_argument("--public-source-readers-sha256", help="Reviewed digest of --public-source-readers.")
    parser.add_argument("--notices-and-sources", type=Path, help="Version-matched public command runtime notices and sources.")
    routes = parser.add_mutually_exclusive_group()
    routes.add_argument("--online-source-build-id", action="append", help="Declare exact desktop-tested source builds; for a repair-only tag pass --repair-only instead.")
    routes.add_argument("--repair-only", action="store_true", help="Prepare an online note with no incoming upgrade edges.")
    args = parser.parse_args()
    if bool(args.public_source_readers) != bool(args.public_source_readers_sha256):
        parser.error("the public source-reader receipt and its reviewed digest are required together")
    if args.check_layout_only or args.check_installer_archive:
        if any(value is not None for value in (args.output, args.notice, args.seven_zip, args.minisign, args.secret_key,
                                               args.maintenance_gate_receipt, args.online_source_build_id,
                                               args.online_source_manifest, args.notices_and_sources,
                                               args.public_source_readers)) or args.risk or args.repair_only or args.online_framework:
            parser.error("layout checks cannot be combined with archive or signing arguments")
        if args.check_layout_only and args.check_installer_archive:
            parser.error("select only one layout check")
        try:
            result = (check_installer_archive(args.candidate, args.check_installer_archive)
                      if args.check_installer_archive else check_sealed_layout(args.candidate))
        except (ValueError, OSError, KeyError, TypeError, AttributeError) as error:
            parser.exit(2, f"{error}\n")
        print(json.dumps(result))
        return
    missing = [flag for flag, value in (("--output", args.output), ("--notice", args.notice)) if value is None]
    if missing:
        parser.error("the following arguments are required: " + ", ".join(missing))
    try:
        readers = ({"path": str(args.public_source_readers), "sha256": args.public_source_readers_sha256}
                   if args.public_source_readers is not None else None)
        result = prepare(args.candidate, args.output, args.notice, args.risk, args.seven_zip, args.minisign, args.secret_key,
                         maintenance_gate_receipt=args.maintenance_gate_receipt,
                         online_sources=[] if args.repair_only else args.online_source_build_id,
                         online_framework=args.online_framework, online_source_manifest=args.online_source_manifest,
                         notices_and_sources=args.notices_and_sources, public_source_readers=readers)
    except (ValueError, OSError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
        parser.exit(2, f"{error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
