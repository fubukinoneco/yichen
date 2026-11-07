"""Create the bounded, build-bound CPU data half of an internal NSIS installer."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import zipfile

from release_source_inputs import ROOT, plain, read_json


SUFFIX = ".cpu-data.zip"
CPU_ROOTS = (
    "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal",
    "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native",
)
FORMAT = "yichen_installer_cpu_data_zip64_v1"
BUFFER_BYTES = 1024 * 1024
U64_MAX = (1 << 64) - 1
HEX = re.compile(r"[0-9a-f]{64}\Z")


def need(condition, code):
    if not condition:
        raise ValueError(code)


def is_cpu_path(name: str) -> bool:
    return any(name.startswith(root + "/") for root in CPU_ROOTS)


def selected_files(manifest):
    need(isinstance(manifest, dict) and manifest.get("schema_version") == 2 and manifest.get("package_profile") == "internal"
         and manifest.get("release_channel") == "internal" and manifest.get("temporary_auth_bypass_capable") is False
         and HEX.fullmatch(str(manifest.get("build_id", ""))), "release.cpu_companion_internal_seal_required")
    records, names = [], set()
    need(isinstance(manifest.get("program_files"), list), "release.cpu_companion_inventory_invalid")
    for row in manifest["program_files"]:
        need(isinstance(row, dict), "release.cpu_companion_inventory_invalid")
        name = row.get("path")
        need(isinstance(name, str), "release.cpu_companion_inventory_invalid")
        parts = PurePosixPath(name).parts
        need(name == "/".join(parts) and not name.startswith("/") and "\\" not in name and ":" not in name
             and all(part not in {"", ".", ".."} and not part.endswith((".", " ")) for part in parts)
             and name.casefold() not in names, "release.cpu_companion_inventory_invalid")
        names.add(name.casefold())
        if is_cpu_path(name):
            need(type(row.get("size_bytes")) is int and 0 <= row["size_bytes"] <= U64_MAX
                 and HEX.fullmatch(str(row.get("sha256", ""))), "release.cpu_companion_inventory_invalid")
            records.append(row)
        elif any(part.casefold() in {"gpt-sovits-minimal", "sovits-native"} for part in parts):
            raise ValueError("release.cpu_companion_exclusion_alias")
    need(all(any(row["path"].startswith(root + "/") for row in records) for root in CPU_ROOTS),
         "release.cpu_companion_both_roots_required")
    need(sum(row["size_bytes"] for row in records) <= U64_MAX, "release.cpu_companion_size_overflow")
    return sorted(records, key=lambda row: row["path"])


def create_companion(candidate: Path, output: Path, *, assets_local_only: bool):
    need(assets_local_only is True, "release.cpu_companion_explicit_local_only_required")
    candidate, output = plain(candidate.absolute()), plain(output.absolute())
    need(candidate.is_dir() and output.parent.is_dir() and not output.exists()
         and str(output).endswith(SUFFIX) and not output.is_relative_to(candidate),
         "release.cpu_companion_create_only_output_required")
    manifest = read_json(candidate / "yichen-release-manifest.json")
    records = selected_files(manifest)
    # Stream the exact sealed files, hashing the bytes fed to deflate rather than trusting a prior path read.
    with output.open("xb") as target:
        with zipfile.ZipFile(target, mode="w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as archive:
            for record in records:
                source = plain(candidate / record["path"])
                before = source.stat()
                need(stat.S_ISREG(before.st_mode) and before.st_nlink == 1 and before.st_size == record["size_bytes"],
                     "release.cpu_companion_source_changed")
                info = zipfile.ZipInfo(record["path"], date_time=(2026, 1, 1, 0, 0, 0))
                info.compress_type, info.create_system = zipfile.ZIP_DEFLATED, 3
                info.external_attr, info.file_size = (stat.S_IFREG | 0o644) << 16, before.st_size
                info._compresslevel = 6
                digest, total = hashlib.sha256(), 0
                with source.open("rb") as incoming, archive.open(info, "w", force_zip64=True) as outgoing:
                    while block := incoming.read(BUFFER_BYTES):
                        total += len(block)
                        need(total <= record["size_bytes"], "release.cpu_companion_source_changed")
                        digest.update(block)
                        outgoing.write(block)
                after = source.stat()
                need(total == record["size_bytes"] and digest.hexdigest() == record["sha256"]
                     and (before.st_ino, before.st_size, before.st_mtime_ns) == (after.st_ino, after.st_size, after.st_mtime_ns),
                     "release.cpu_companion_source_changed")
        target.flush()
        os.fsync(target.fileno())
    with output.open("rb") as stream:
        archive_digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"schema_version": 1, "format": FORMAT, "file_suffix": SUFFIX, "build_id": manifest["build_id"],
            "sha256": archive_digest, "length": output.stat().st_size, "uncompressed_bytes": sum(row["size_bytes"] for row in records),
            "file_count": len(records), "roots": list(CPU_ROOTS), "internal_user_assets_local_only_approved": True,
            "public_redistribution_approved": False, "model_inference_tested": False}


def companion_binding(compiled, installer: Path, manifest=None):
    """Validate metadata/existence; consumers hash their open stream before extraction or publication."""
    value = compiled.get("cpu_data_companion")
    if value is None:
        return None
    fields = {"schema_version", "format", "file_suffix", "build_id", "sha256", "length", "uncompressed_bytes", "file_count", "roots",
              "internal_user_assets_local_only_approved", "public_redistribution_approved", "model_inference_tested"}
    need(isinstance(value, dict) and set(value) == fields and type(value.get("schema_version")) is int
         and value["schema_version"] == 1 and value.get("format") == FORMAT
         and value.get("file_suffix") == SUFFIX and value.get("build_id") == compiled.get("build_id")
         and HEX.fullmatch(str(value.get("build_id", ""))) and HEX.fullmatch(str(value.get("sha256", "")))
         and value.get("roots") == list(CPU_ROOTS) and value.get("internal_user_assets_local_only_approved") is True
         and value.get("public_redistribution_approved") is False and value.get("model_inference_tested") is False
         and compiled.get("package_profile") == "internal" and compiled.get("release_channel") == "internal",
         "release.cpu_companion_binding_invalid")
    for key in ("length", "uncompressed_bytes", "file_count"):
        need(type(value.get(key)) is int and 0 < value[key] <= U64_MAX, "release.cpu_companion_binding_invalid")
    if manifest is not None:
        records = selected_files(manifest)
        need(value["file_count"] == len(records) and value["uncompressed_bytes"] == sum(row["size_bytes"] for row in records)
             and value["build_id"] == manifest["build_id"], "release.cpu_companion_inventory_binding_changed")
    archive = plain(Path(str(installer) + SUFFIX))
    try:
        metadata = archive.stat()
    except OSError as error:
        raise ValueError("release.cpu_companion_unavailable_or_changed") from error
    need(stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1 and metadata.st_size == value["length"],
         "release.cpu_companion_unavailable_or_changed")
    return value


def cpu_readiness(report, binding):
    need(binding is not None and report.get("schema_version") == 1 and report.get("profile") == "cpu"
         and report.get("core_ready") is True and report.get("cpu_sovits_required_files_ready") is True
         and report.get("inference_tested") is False, "release.cpu_required_files_not_ready")
    return {"core_ready": True, "cpu_sovits_required_files_ready": True,
            "selected_profile_ready": report.get("selected_profile_ready") is True,
            "internal_user_assets_local_only_approved": binding["internal_user_assets_local_only_approved"],
            "public_redistribution_approved": False, "model_inference_tested": False,
            "selected_voice_and_reference_verified": False,
            "selected_optional_not_ready": [{key: row.get(key) for key in ("id", "state", "reason_code", "redistribution")}
                                            for row in report.get("artifacts", [])
                                            if row.get("selected") is True and row.get("state") != "satisfied"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--assets-local-only", action="store_true", required=True)
    args = parser.parse_args()
    need(args.output.absolute().is_relative_to(ROOT / "build")
         and args.candidate_root.absolute().is_relative_to(ROOT / "build"), "release.cpu_companion_outside_build")
    print(json.dumps(create_companion(args.candidate_root, args.output, assets_local_only=args.assets_local_only), sort_keys=True))


if __name__ == "__main__":
    main()
