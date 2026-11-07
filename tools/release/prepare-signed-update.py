"""Prepare one whole-program archive for the installer and signed updates; never uploads."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import subprocess
import zipfile

MAX_ASSET = 2 * 1024**3 - 1
VOLUME_SIZE = 2000 * 1024**2
CATALOG = "dependency-catalog.json"
MANIFEST = "yichen-release-manifest.json"
LOCK = "runtime/maintenance/dependencies.json"
INSTALLER_DESCRIPTOR = "installer-program.json"
INSTALLER_KIND = "installer_whole_program_archive"
MAX_DESCRIPTOR_BYTES = 256 * 1024
MAX_CATALOG_BYTES = 16 * 1024**2
MAX_MANIFEST_BYTES = 128 * 1024**2
HEX = re.compile(r"[0-9a-f]{64}\Z")
MAINTENANCE_ENTRYPOINTS = ("maintenance.ps1", "check-deps.bat", "update-deps.bat", "update.bat")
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


def admit_layout(manifest: dict, catalog: dict) -> None:
    if type(catalog.get("schema_version")) is not int or catalog["schema_version"] != 2:
        raise ValueError("release.explicit_catalog_v2_required")
    files = {entry["path"]: entry for entry in manifest["program_files"]}
    if len({path.casefold() for path in files}) != len(manifest["program_files"]):
        raise ValueError("release.duplicate_sealed_program_path")
    if not all(type(files.get(path, {}).get("size_bytes")) is int and files[path]["size_bytes"] > 0
               for path in (*MAINTENANCE_ENTRYPOINTS, LOCK, "runtime/maintenance/yichen-updater.exe")):
        raise ValueError("release.sealed_maintenance_entrypoints_required")
    artifacts = {entry["id"]: entry for entry in catalog["artifacts"]}
    if len(artifacts) != len(catalog["artifacts"]):
        raise ValueError("release.dependency_catalog_invalid")
    for required in ("ocr-runtime", "speech-tts", "speech-stt", "sovits-weights"):
        item = artifacts.get(required, {})
        if item.get("packaging_preference") != "must_bundle":
            raise ValueError("release.required_models_and_ocr_must_bundle")
        probe = item.get("probe", {})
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
    folded = {path.casefold() for path in files}
    for path in folded:
        if "/runtime/gpt-sovits-minimal/python-runtime/" in path:
            raise ValueError("release.optional_sovits_environment_must_be_external")
    for identifier in ("llama-runtime", "local-llm-weights"):
        item = artifacts.get(identifier, {})
        if any(entry["path"].casefold() in folded for entry in item.get("probe", {}).get("files", [])):
            raise ValueError("release.optional_llm_assets_must_be_external")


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


def _sealed_layout(candidate: Path) -> tuple[dict, bytes]:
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
    admit_layout(manifest, json.loads(raw, object_pairs_hook=_unique_pairs))
    return manifest, raw_manifest


def check_sealed_layout(candidate: Path) -> dict:
    """Check layout metadata after the caller has verified the program inventory."""
    manifest, _ = _sealed_layout(candidate.absolute())
    return {"status": "sealed_catalog_layout_admitted", "schema_version": 2, "build_id": manifest["build_id"]}


def _program_binding(manifest: dict, raw_manifest: bytes) -> tuple[dict, int]:
    lock = next(entry for entry in manifest["program_files"] if entry["path"] == LOCK)
    return ({"build_id": manifest["build_id"], "version": manifest["version"],
             "manifest_sha256": hashlib.sha256(raw_manifest).hexdigest(), "dependency_lock_sha256": lock["sha256"]},
            len(raw_manifest) + sum(entry["size_bytes"] for entry in manifest["program_files"]))


def check_installer_archive(candidate: Path, root: Path) -> dict:
    """Bind an installer to this candidate and an exact, complete volume set before compiling."""
    candidate, root = candidate.absolute(), root.absolute()
    if root.is_relative_to(candidate) or candidate.is_relative_to(root):
        raise ValueError("release.installer_archive_overlaps_candidate")
    manifest, raw_manifest = _sealed_layout(candidate)
    binding, expanded = _program_binding(manifest, raw_manifest)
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
    return {"status": "sealed_catalog_layout_admitted", "schema_version": 2, **binding,
            "archive_root": str(root), "descriptor_sha256": hashlib.sha256(raw).hexdigest(), "program": program}


def _create_archive(candidate: Path, output: Path, paths: list[str], expanded: int, seven_zip: Path | None) -> dict:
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
        subprocess.run([str(seven_zip), "a", "-tzip", "-mm=Deflate", "-mx=6", "-scsUTF-8", "-spd",
                        f"-v{VOLUME_SIZE}b", str(archive), "@" + str(_file_list(output, paths))], cwd=candidate, check=True)
        parts = sorted(output.glob("program.zip.[0-9][0-9][0-9]"))
        if not 1 <= len(parts) <= 100 or [part.name for part in parts] != [f"program.zip.{i:03}" for i in range(1, len(parts) + 1)]:
            raise ValueError("release.split_volumes_missing")
        if len(parts) == 1:
            parts[0].rename(archive)
            parts = [archive]
    combined = hashlib.sha256()
    rows, total = [], 0
    for part in parts:
        plain(part)
        info = part.stat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= MAX_ASSET:
            raise ValueError("release.asset_limit_exceeded")
        local = hashlib.sha256()
        length = 0
        with part.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                length += len(chunk)
                if length > info.st_size:
                    raise ValueError("release.archive_changed")
                local.update(chunk)
                combined.update(chunk)
        after = part.stat()
        if length != info.st_size or (after.st_mtime_ns, after.st_ino) != (info.st_mtime_ns, info.st_ino):
            raise ValueError("release.archive_changed")
        rows.append({"name": part.name, "size_bytes": length, "sha256": local.hexdigest()})
        total += length
    return {"format": "zip" if len(parts) == 1 else "7zip_split_zip", "name": archive.name,
            "size_bytes": total, "sha256": combined.hexdigest(), "expanded_size_bytes": expanded, "parts": rows}


def prepare(candidate: Path, output: Path, notice: str, risks: list[str], seven_zip: Path | None,
            signer: Path | None, key: Path | None) -> dict:
    candidate = candidate.absolute()
    output = output.absolute()
    plain(candidate)
    plain(output.parent)
    if output.exists() or output == candidate or output.is_relative_to(candidate):
        raise ValueError("release.fresh_external_output_required")
    if candidate.is_relative_to(output):
        raise ValueError("release.fresh_external_output_required")
    manifest, raw_manifest = _sealed_layout(candidate)
    sources = manifest.get("activation", {}).get("validated_from_build_ids", [])
    if not notice.strip() or "\0" in notice or len(notice.encode()) > 32768 or len(risks) > 32 or any("\0" in risk or len(risk.encode()) > 4096 for risk in risks):
        raise ValueError("release.notice_invalid")
    if (signer is None) != (key is None):
        raise ValueError("release.signer_and_external_key_required")
    if key is not None:
        if not sources:
            raise ValueError("release.validated_sources_required")
        plain(key)
        if key.absolute().is_relative_to(candidate) or key.absolute().is_relative_to(output):
            raise ValueError("release.signing_key_must_remain_external")
    helper = candidate / "runtime/maintenance/yichen-updater.exe"
    plain(helper)
    subprocess.run([str(helper), "verify", str(candidate)], check=True)
    output.mkdir()
    paths = sorted([record["path"] for record in manifest["program_files"]] + [MANIFEST])
    binding, expanded = _program_binding(manifest, raw_manifest)
    program = _create_archive(candidate, output, paths, expanded, seven_zip)
    descriptor_path = output / INSTALLER_DESCRIPTOR
    _write_new_json(descriptor_path, {"schema_version": 1, "kind": INSTALLER_KIND, **binding, "program": program})
    note = {"schema_version": 1, "platform": "windows-x86_64", **binding, "supported_sources": sources, "notice": notice,
            "known_risks": risks, "preserve_policy": "all_user_data_and_external_dependencies",
            "user_data_changes": [], "official_provider_ids": OFFICIAL_IDS, "program": program}
    assets = [str(output / part["name"]) for part in program["parts"]]
    note_path = output / "update.json"
    if sources:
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
            "installer_descriptor": str(descriptor_path), "assets": assets}


def _write_new_json(path: Path, value: dict) -> None:
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write("\n")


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
    parser.add_argument("--notice")
    parser.add_argument("--risk", action="append", default=[])
    parser.add_argument("--seven-zip", type=Path)
    parser.add_argument("--minisign", type=Path)
    parser.add_argument("--secret-key", type=Path)
    args = parser.parse_args()
    if args.check_layout_only or args.check_installer_archive:
        if any(value is not None for value in (args.output, args.notice, args.seven_zip, args.minisign, args.secret_key)) or args.risk:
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
    print(json.dumps(prepare(args.candidate, args.output, args.notice, args.risk,
                             args.seven_zip, args.minisign, args.secret_key), indent=2))


if __name__ == "__main__":
    main()
