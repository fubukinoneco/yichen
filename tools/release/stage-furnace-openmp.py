"""Stage or verify the reviewed 0.2.1 Furnace LLVM OpenMP replacement; never package or sign."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from tools.release.furnace_release_assets import (
    FURNACE_MANIFEST, FURNACE_ROOT, OPENMP_CACHE, OPENMP_INNER, OPENMP_OUTER, QWEN_NOTICE_SOURCE,
    SOURCE_SNAPSHOT, STOCK_OPENMP, _reviewer, assert_openmp_locks, assert_openmp_snapshot, canonical_reviewer, openmp_notices, openmp_pin,
    openmp_replacements, require_bytes, under, uses_llvm_openmp,
)
from tools.release.release_archive_io import open_asset
from tools.release.release_source_inputs import ROOT, plain, read_json


MANIFEST = "yichen-release-manifest.json"
SIDECAR = "runtime/beichen-sidecar-manifest.json"
SIDECAR_ROOT = "runtime/beichen-sidecar"


def _encode(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def _write_new(path, raw):
    with plain(path).open("xb") as stream:
        stream.write(raw)


def _pinned_raw(path, lock):
    size = lock["size_bytes"]
    with open_asset(plain(path)) as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != size:
            raise ValueError(f"release.furnace_member_changed:{path.name}")
        raw = stream.read(size + 1)
    if len(raw) != size or hashlib.sha256(raw).hexdigest() != lock["sha256"]:
        raise ValueError(f"release.furnace_member_changed:{path.name}")
    return raw


def sidecar_inventory(candidate: Path) -> tuple[dict, dict]:
    receipt = read_json(candidate / SIDECAR)
    if (receipt.get("schema_version") != 1 or receipt.get("runtime_id") != "beichen-sidecar"
            or receipt.get("platform") != "windows-x86_64"):
        raise ValueError("release.furnace_sidecar_inventory_invalid")
    payload = {f"{SIDECAR_ROOT}/{item['path']}": item for item in receipt["files"]}
    if len({path.casefold() for path in payload}) != len(receipt["files"]):
        raise ValueError("release.furnace_sidecar_inventory_invalid")
    return receipt, payload


def _sealed_rows(payload):
    return {path: {"path": path, "size_bytes": row["length"], "sha256": row["sha256"]} for path, row in payload.items()}


def _reviewer_set(files, expected):
    if {path: row for path, row in files.items() if under(path, FURNACE_ROOT)} != {row["path"]: row for row in expected}:
        raise ValueError("release.furnace_sidecar_inventory_invalid")


def source_check(root):
    replacements = openmp_replacements(root)
    _pinned_raw(root / OPENMP_CACHE, replacements[OPENMP_INNER])
    for row in openmp_notices(root):
        _pinned_raw(root / QWEN_NOTICE_SOURCE / Path(row["path"]).name, row)


def prepare_source(installer: Path, seven_zip: Path, root: Path) -> None:
    pin = openmp_pin(root)
    installer, seven_zip = (plain(Path(os.path.abspath(path))) for path in (installer, seven_zip))
    output = plain(root / OPENMP_CACHE)
    if output.exists():
        raise ValueError("release.furnace_openmp_cache_already_exists")
    # Keep the exact verified archive open without sharing writes or replacement during extraction.
    with open_asset(installer) as source:
        info = os.fstat(source.fileno())
        if (info.st_nlink != 1 or info.st_size != pin["installer"]["size_bytes"]
                or hashlib.file_digest(source, "sha256").hexdigest() != pin["installer"]["sha256"]):
            raise ValueError("release.furnace_openmp_installer_changed")
        payload = subprocess.run([str(seven_zip), "e", "-so", "-bso0", "-bsp0", str(installer), pin["library"]["member"]],
                                 check=True, capture_output=True, timeout=180).stdout
    if len(payload) != pin["library"]["size_bytes"] or hashlib.sha256(payload).hexdigest() != pin["library"]["sha256"]:
        raise ValueError("release.furnace_openmp_vendor_dll_changed")
    output.parent.mkdir(parents=True, exist_ok=True)
    _write_new(output, payload)


def stage(candidate: Path, root: Path) -> dict:
    manifest = read_json(candidate / MANIFEST)
    if (manifest.get("schema_version") != 1 or not uses_llvm_openmp(manifest)
            or "program_files" in manifest or any(plain(candidate / name).exists() for name in ("data", "resource-data"))):
        raise ValueError("release.furnace_openmp_unsealed_windows_candidate_required")
    replacements = openmp_replacements(root)
    notices = openmp_notices(root)
    _, old = canonical_reviewer(root)
    _, projected, replacement_locks = _reviewer(root, True)
    receipt, inventory = sidecar_inventory(candidate)
    _reviewer_set(_sealed_rows(inventory), old["llama-runtime"])

    stock = {path: {"path": path, **STOCK_OPENMP} for path in replacements}
    stock[FURNACE_MANIFEST] = next(row for row in old["llama-runtime"] if row["path"] == FURNACE_MANIFEST)
    for path, row in stock.items():
        if _sealed_rows({path: inventory.get(path, {"length": 0, "sha256": ""})})[path] != row:
            raise ValueError("release.furnace_openmp_original_slot_changed")
        require_bytes(candidate / path, row)

    dll = _pinned_raw(root / OPENMP_CACHE, replacements[OPENMP_INNER])
    raw = {path: dll for path in replacements}
    raw[FURNACE_MANIFEST] = projected
    for row in notices:
        raw[row["path"]] = _pinned_raw(root / QWEN_NOTICE_SOURCE / Path(row["path"]).name, row)
    for path, content in raw.items():
        if path in inventory:
            inventory[path].update(length=len(content), sha256=hashlib.sha256(content).hexdigest())
    rewritten = _sealed_rows(inventory)
    _reviewer_set(rewritten, replacement_locks["llama-runtime"])
    assert_openmp_locks(root, rewritten | {row["path"]: row for row in notices})

    raw[SIDECAR] = _encode(receipt)
    writes = []
    for path, content in raw.items():
        destination = plain(candidate / path)
        if path in stock or path == SIDECAR:
            staging = destination.with_name(destination.name + ".furnace-stage")
            _write_new(staging, content)
            writes.append((staging, destination))
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            _write_new(destination, content)
    for staging, destination in writes:
        os.replace(staging, destination)
    return {"status": "staged_unsealed_021_furnace_openmp", "replacements": sorted(replacements),
            "notices": [row["path"] for row in notices]}


def check_seal(candidate: Path, root: Path) -> dict:
    manifest = read_json(candidate / MANIFEST)
    if (manifest.get("schema_version") != 2 or not uses_llvm_openmp(manifest)
            or manifest.get("activation", {}).get("startup_protocol") != 2):
        raise ValueError("release.furnace_openmp_sealed_021_candidate_required")
    sealed = {row["path"]: row for row in manifest["program_files"]}
    assert_openmp_locks(root, sealed)
    require_bytes(candidate / SOURCE_SNAPSHOT, sealed[SOURCE_SNAPSHOT])
    assert_openmp_snapshot(root, read_json(candidate / SOURCE_SNAPSHOT))
    _, canonical = canonical_reviewer(root, llvm_openmp=True)
    _reviewer_set(sealed, canonical["llama-runtime"])
    require_bytes(candidate / SIDECAR, sealed[SIDECAR])
    _, inventory = sidecar_inventory(candidate)
    sidecar = _sealed_rows(inventory)
    _reviewer_set(sidecar, canonical["llama-runtime"])
    for row in [*canonical["llama-runtime"], openmp_replacements(root)[OPENMP_OUTER], *openmp_notices(root)]:
        if under(row["path"], SIDECAR_ROOT) and sidecar.get(row["path"]) != row:
            raise ValueError("release.furnace_openmp_sidecar_seal_mismatch")
        require_bytes(candidate / row["path"], row)
    return {"status": "sealed_021_furnace_openmp_verified", "build_id": manifest["build_id"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--candidate", type=Path)
    mode.add_argument("--check-source", action="store_true")
    mode.add_argument("--llvm-installer", type=Path)
    parser.add_argument("--seven-zip", type=Path)
    parser.add_argument("--check-seal", action="store_true")
    args = parser.parse_args()
    try:
        if args.check_seal and args.candidate is None or (args.seven_zip is None) != (args.llvm_installer is None):
            raise ValueError("release.furnace_openmp_invalid_arguments")
        if args.llvm_installer is not None:
            prepare_source(args.llvm_installer, args.seven_zip, ROOT)
            result = {"status": "reviewed_openmp_cache_prepared", "path": OPENMP_CACHE}
        elif args.check_source:
            source_check(ROOT)
            result = {"status": "reviewed_openmp_cache_verified"}
        else:
            candidate = plain(Path(os.path.abspath(args.candidate)))
            areas = (ROOT / "build", ROOT / "dist", ROOT / ".tmp/managed-runs")
            if not any(candidate != area and candidate.is_relative_to(area) for area in areas):
                raise ValueError("release.furnace_openmp_unowned_candidate")
            result = check_seal(candidate, ROOT) if args.check_seal else stage(candidate, ROOT)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        parser.exit(2, f"{error}\n")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
