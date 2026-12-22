"""Plan or prepare the Windows whole-version file-delta assets; never upload."""
from __future__ import annotations

import argparse
import hashlib
import importlib
from itertools import groupby
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import BinaryIO
from unicodedata import category

ROOT = Path(__file__).resolve().parents[2]
if __name__ == "__main__":
    if sys.flags.safe_path:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    sys.path.insert(0, str(ROOT))

from release_provenance import scoped
from release_source_inputs import plain

archive = importlib.import_module("prepare-signed-update")

INDEX = "update-delta.json"
SIGNATURE = INDEX + ".minisig"
MANIFEST_ASSET = "delta-manifest.json"
KIND = "yichen_file_delta_v1"
MAX_ASSET = archive.MAX_ASSET
MAX_ASSETS = 100
MAX_FILES = 250_000
MAX_INDEX_BYTES = 16 * 1024**2
MAX_MANIFEST_BYTES = 32 * 1024**2
MAX_SIGNATURE_BYTES = 4096
MAX_LOCK_BYTES = 2 * 1024**2
RELEASE_AREAS = ("build", "dist")
CANDIDATE_AREAS = (*RELEASE_AREAS, ".validation", ".tmp")
EMPTY_SHA256 = hashlib.sha256(b"").hexdigest()
RESERVED_ROOTS = frozenset({"data", "resource-data", "runtime_state", "logs", "reports", ".validation",
                            "backups", "releases", ".r", ".yu", "active-release.json", "active-release.next.json",
                            archive.MANIFEST, "sha256sums.txt"})
RESERVED_FOLDED = frozenset(part.upper() for part in RESERVED_ROOTS)
DEVICE = re.compile(r"(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9\u00b9\u00b2\u00b3])\Z")


def _component(part: str) -> bool:
    return (bool(part) and not part.endswith((" ", "."))
            and not any(c in '\\/:<>"|?*' or category(c) == "Cc" for c in part)
            and not DEVICE.fullmatch(part.split(".", 1)[0].rstrip(" ").lower().upper()))


def _local(path: Path) -> Path:
    path = path.absolute()
    if ((os.name == "nt" and not re.fullmatch(r"[A-Za-z]:", path.drive))
            or not all(_component(part) for part in path.parts[1:])):
        raise ValueError("release.delta_local_path_required")
    return plain(path)


def _owned(path: Path, root: Path, areas: tuple[str, ...]) -> Path:
    path = scoped(_local(path), root, areas)
    if (not path.is_relative_to(root) or any(part.lower() in {"data", "resource-data"}
                                            for part in path.relative_to(root).parts)):
        raise ValueError("release.delta_owned_program_path_required")
    return path


def _ordinary(path: Path) -> os.stat_result:
    info = plain(path).lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("release.delta_ordinary_file_required")
    return info


def _sha(value: object) -> bool:
    return isinstance(value, str) and archive.HEX.fullmatch(value) is not None


def _file_rows(manifest: dict) -> list[dict]:
    rows = manifest["program_files"]
    if not isinstance(rows, list) or not 1 <= len(rows) <= MAX_FILES:
        raise ValueError("release.delta_file_count_invalid")
    known: dict[str, tuple[str, bool]] = {}
    files = []
    for row in rows:
        path, size, digest = row["path"], row["size_bytes"], row["sha256"]
        if (not isinstance(path, str) or not 0 < len(path.encode("utf-8")) <= 1024
                or type(size) is not int or size < 0 or not _sha(digest)
                or (size == 0 and digest != EMPTY_SHA256)):
            raise ValueError("release.delta_sealed_file_invalid")
        if size > MAX_ASSET:
            raise ValueError(f"release.delta_file_exceeds_asset_limit:{path}")
        parts = path.split("/")
        if (parts[0].lower().upper() in RESERVED_FOLDED
                or any(not _component(part) or len(part.encode("utf-16-le")) > 510 for part in parts)):
            raise ValueError(f"release.delta_program_path_invalid:{path!r}")
        # A Windows alias can occur at a directory prefix even when leaf names differ.
        for index in range(len(parts)):
            prefix = "/".join(parts[:index + 1])
            key = prefix.lower().upper()
            directory = index < len(parts) - 1
            previous = known.setdefault(key, (prefix, directory)) if directory else known.get(key)
            if (directory and previous != (prefix, True)) or (not directory and previous is not None):
                raise ValueError(f"release.delta_program_path_collision:{path!r}")
            if not directory:
                known[key] = (prefix, False)
        files.append({"path": path, "size_bytes": size, "sha256": digest})
    lock = next((row for row in files if row["path"] == archive.LOCK), None)
    if lock is None or not 0 < lock["size_bytes"] <= MAX_LOCK_BYTES:
        raise ValueError("release.delta_dependency_lock_invalid")
    return sorted(files, key=lambda row: row["path"])


def _asset_name(index: int) -> str:
    return f"delta-{index:03}.bin"


def _index_bytes(index: dict) -> bytes:
    raw = (json.dumps(index, ensure_ascii=False, separators=(",", ":"), allow_nan=False) + "\n").encode("utf-8")
    if len(raw) > MAX_INDEX_BYTES:
        raise ValueError("release.delta_index_limit_exceeded")
    return raw


def _plan(candidate: Path, root: Path, notices_and_sources: Path | None = None) -> tuple[dict, dict, bytes, int]:
    if not candidate.is_dir():
        raise ValueError("release.delta_candidate_directory_required")
    if not 0 < _ordinary(candidate / archive.MANIFEST).st_size <= MAX_MANIFEST_BYTES:
        raise ValueError("release.delta_manifest_limit_exceeded")
    manifest, raw_manifest, _ = archive._sealed_layout(candidate, signing=True, notices_and_sources=notices_and_sources)
    version = manifest.get("version")
    if (not isinstance(version, str) or not version or manifest.get("product") != "\u6613\u8fb0"
            or manifest.get("platform") != "windows-x86_64" or manifest.get("distribution") != "portable-release"
            or manifest.get("executable") != "yichen.exe" or manifest.get("data_directory") != "data"):
        raise ValueError("release.delta_portable_release_required")
    if len(raw_manifest) > MAX_MANIFEST_BYTES:
        raise ValueError("release.delta_manifest_limit_exceeded")
    if archive.is_formal_target(version):
        archive.load_policy(root).require_candidate(manifest)
    # The same indexed payload services exact-build repair even when no
    # previous build is eligible for an online upgrade.
    archive.select_online_sources(manifest)

    files, assets, used = _file_rows(manifest), [], 0
    for row in files:
        size = row["size_bytes"]
        if used + size > MAX_ASSET:
            assets.append({"name": _asset_name(len(assets) + 1), "size_bytes": used, "sha256": EMPTY_SHA256})
            used = 0
            if len(assets) >= MAX_ASSETS:
                raise ValueError("release.delta_asset_count_exceeded")
        row.update(asset=_asset_name(len(assets) + 1), offset=used)
        used += size
    # The verified dependency lock ensures at least one positive-length member.
    assets.append({"name": _asset_name(len(assets) + 1), "size_bytes": used, "sha256": EMPTY_SHA256})
    target = {"version": version, "build_id": manifest["build_id"],
              "manifest_sha256": hashlib.sha256(raw_manifest).hexdigest(), "manifest_size_bytes": len(raw_manifest)}
    index = {"schema_version": 1, "kind": KIND, "target": target, "procedure_id": None, "assets": assets, "files": files}
    return index, manifest, raw_manifest, len(_index_bytes(index))


def _summary(index: dict, index_bytes: int) -> dict:
    payload_size = sum(asset["size_bytes"] for asset in index["assets"])
    return {"schema_version": 1, "kind": "whole_version_file_delta_preparation", "target": index["target"],
            "index_size_bytes": index_bytes, "file_count": len(index["files"]),
            "payload_size_bytes": payload_size, "asset_sizes": {row["name"]: row["size_bytes"] for row in index["assets"]},
            "publishable": False, "external_publication_and_acceptance_required": True}


def plan(candidate: Path, *, root: Path = ROOT, notices_and_sources: Path | None = None,
         online_source_manifest: Path | None = None) -> dict:
    root = _local(root).resolve(strict=True)
    candidate = _owned(candidate, root, CANDIDATE_AREAS)
    index, manifest, _, size = _plan(candidate, root, notices_and_sources)
    summary = _summary(index, size)
    if online_source_manifest is not None:
        # The signed note must bind a reviewed predecessor, not just a lower version.
        original = archive.read_bounded(online_source_manifest.absolute(), MAX_MANIFEST_BYTES)
        selected, digest = archive._bind_online_source(original, manifest, None)
        summary.update(source_build_ids=selected, source_manifest_sha256=digest)
    return {**summary, "status": "metadata_plan_only", "payload_verified": False, "candidate": str(candidate)}


def _identity(info: os.stat_result) -> tuple[int, ...]:
    return info.st_dev, info.st_ino, info.st_nlink, stat.S_IFMT(info.st_mode), info.st_size, info.st_mtime_ns


def _pack_file(path: Path, row: dict, stream: BinaryIO, asset_hash) -> None:
    before = _ordinary(path)
    remaining = row["size_bytes"]
    error = f"release.delta_sealed_file_changed:{row['path']}"
    if before.st_size != remaining:
        raise ValueError(error)
    digest = hashlib.sha256()
    with path.open("rb") as source:
        if _identity(os.fstat(source.fileno())) != _identity(before):
            raise ValueError(error)
        while remaining:
            data = source.read(min(1024**2, remaining))
            if not data:
                raise ValueError(error)
            if stream.write(data) != len(data):
                raise OSError("release.delta_asset_write_failed")
            digest.update(data)
            asset_hash.update(data)
            remaining -= len(data)
        if (source.read(1) or digest.hexdigest() != row["sha256"]
                or _identity(os.fstat(source.fileno())) != _identity(before)
                or _identity(_ordinary(path)) != _identity(before)):
            raise ValueError(error)


def _pack(candidate: Path, stage: Path, index: dict) -> None:
    pending = groupby(index["files"], key=lambda row: row["asset"])
    for asset, (name, rows) in zip(index["assets"], pending, strict=True):
        digest = hashlib.sha256()
        with (stage / name).open("xb") as stream:
            for row in rows:
                if stream.tell() != row["offset"]:
                    raise ValueError("release.delta_asset_offset_mismatch")
                _pack_file(candidate / row["path"], row, stream, digest)
            if name != asset["name"] or stream.tell() != asset["size_bytes"]:
                raise ValueError("release.delta_asset_length_mismatch")
        asset["sha256"] = digest.hexdigest()


def _write(path: Path, data: bytes) -> None:
    with path.open("xb") as stream:
        if stream.write(data) != len(data):
            raise OSError("release.delta_metadata_write_failed")


def _run(exe: Path, args: list[str], error: str) -> None:
    try:
        subprocess.run([str(exe), *args], cwd=exe.parent, check=True, stdout=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        raise ValueError(error) from None


def _sign(stage: Path, raw: bytes, signer: Path, key: Path, public_key: Path) -> None:
    index, signature = str(stage / INDEX), str(stage / SIGNATURE)
    _run(signer, ["-S", "-s", str(key), "-m", index, "-x", signature], "release.delta_signing_failed")
    try:
        signature_size = _ordinary(stage / SIGNATURE).st_size
    except FileNotFoundError:
        raise ValueError("release.delta_signature_missing_or_invalid") from None
    if not 0 < signature_size <= MAX_SIGNATURE_BYTES:
        raise ValueError("release.delta_signature_missing_or_invalid")
    _run(signer, ["-V", "-p", str(public_key), "-m", index, "-x", signature], "release.delta_signature_verification_failed")
    if archive.read_bounded(stage / INDEX, MAX_INDEX_BYTES) != raw:
        raise ValueError("release.delta_index_changed_during_signing")


def prepare(candidate: Path, output: Path, evidence: Path, verifier: Path, *, root: Path = ROOT,
            signer: Path | None = None, key: Path | None = None, public_key: Path | None = None,
            maintenance_gate_receipt: Path | None = None, notices_and_sources: Path | None = None,
            public_source_readers: dict | None = None) -> dict:
    root = _local(root).resolve(strict=True)
    sign = any(value is not None for value in (signer, key, public_key))
    if sign and any(value is None for value in (signer, key, public_key)):
        raise ValueError("release.delta_signer_and_external_keys_required")
    candidate = _owned(candidate, root, CANDIDATE_AREAS)
    output = _owned(output, root, RELEASE_AREAS if sign else (*RELEASE_AREAS, ".tmp"))
    evidence = _owned(evidence, root, (".validation",))
    locations = (candidate, output, evidence)
    if (any(a.is_relative_to(b) or b.is_relative_to(a) for i, a in enumerate(locations) for b in locations[i + 1:])
            or any(path.exists() or not path.parent.is_dir() for path in (output, evidence))):
        raise ValueError("release.delta_fresh_disjoint_output_and_evidence_required")

    tools = []
    for path in (verifier, signer, key, public_key):
        if path is None:
            continue
        path = _local(path).resolve(strict=True)
        if any(path.is_relative_to(location) for location in locations):
            raise ValueError("release.delta_tools_and_keys_must_remain_external")
        _ordinary(path)
        tools.append(path)
    verifier = tools[0]

    report = {"schema_version": 1, "kind": "whole_version_file_delta_preparation",
              "status": "HOLD_file_delta_preparation_failed", "candidate": str(candidate), "output": str(output),
              "staged_output": None, "publishable": False, "signature_created": False}
    with evidence.open("x", encoding="utf-8", newline="\n") as receipt:
        try:
            index, manifest, raw_manifest, size = _plan(candidate, root, notices_and_sources)
            report.update(_summary(index, size))
            if manifest["package_profile"] == "internal":
                report["maintenance_gate"] = archive.verify_candidate_receipt(
                    maintenance_gate_receipt, candidate, sealed=(manifest, index["target"]["manifest_sha256"]), root=root)
            elif maintenance_gate_receipt is not None:
                raise ValueError("release.maintenance_gate_internal_v2_candidate_required")
            if public_source_readers is not None or (sign and archive.rolling_successor(manifest)):
                archive.public_reader_digests(root, candidate, manifest, index["target"]["manifest_sha256"], public_source_readers)
                report["source_readers"] = public_source_readers
            needed = report["payload_size_bytes"] + len(raw_manifest) + size + (MAX_SIGNATURE_BYTES if sign else 0)
            if shutil.disk_usage(output.parent).free < needed:
                raise ValueError("release.delta_insufficient_output_space")
            _run(verifier, ["verify", str(candidate)], "release.delta_native_verification_failed")
            stage = Path(tempfile.mkdtemp(prefix="dl-", dir=output.parent))
            report["staged_output"] = str(stage)
            _pack(candidate, stage, index)
            if archive.read_bounded(candidate / archive.MANIFEST, MAX_MANIFEST_BYTES) != raw_manifest:
                raise ValueError("release.delta_candidate_manifest_changed")
            _write(stage / MANIFEST_ASSET, raw_manifest)
            raw_index = _index_bytes(index)
            _write(stage / INDEX, raw_index)
            attachments = [INDEX, MANIFEST_ASSET, *(row["name"] for row in index["assets"])]
            if sign:
                _sign(stage, raw_index, *tools[1:])
                attachments.append(SIGNATURE)
            if {entry.name for entry in stage.iterdir()} != set(attachments) or output.exists() or output.is_symlink():
                raise ValueError("release.delta_output_conflict")
            # On Windows rename refuses an existing destination. Failed staging remains separate from the output.
            stage.rename(output)
            report.update(status="prepared_signed_delta_not_accepted" if sign else "prepared_unsigned_diagnostic_only",
                          staged_output=None, signature_created=sign, attachments=attachments,
                          index_sha256=hashlib.sha256(raw_index).hexdigest())
        except Exception as error:
            report["failure"] = str(error)
            raise
        finally:
            json.dump(report, receipt, indent=2, ensure_ascii=True)
            receipt.write("\n")
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True, help="Exact, sealed x64 PortableRelease target.")
    parser.add_argument("--notices-and-sources", type=Path, help="Version-matched public command runtime notices and sources.")
    parser.add_argument("--online-source-manifest", type=Path, help="With --plan, check the original manifest against the target's reviewed sources.")
    parser.add_argument("--plan", action="store_true", help="Read sealed metadata and estimate output, without verifying payload or writing files.")
    parser.add_argument("--output", type=Path, help="New package directory in build/ or dist/ (.tmp/ for unsigned diagnostics).")
    parser.add_argument("--evidence", type=Path, help="New preparation receipt in .validation/.")
    parser.add_argument("--verifier", type=Path, help="Trusted first-party yichen-updater executable outside the candidate.")
    parser.add_argument("--minisign", type=Path)
    parser.add_argument("--secret-key", type=Path)
    parser.add_argument("--public-key", type=Path, help="Minisign public-key file matching the update channel; required when signing.")
    parser.add_argument("--maintenance-gate-receipt", type=Path, help="Required when preparing an internal candidate.")
    parser.add_argument("--public-source-readers", type=Path, help="Original reader receipt for this sealed successor.")
    parser.add_argument("--public-source-readers-sha256", help="Reviewed digest of --public-source-readers.")
    args = parser.parse_args()
    required = (args.output, args.evidence, args.verifier)
    if bool(args.public_source_readers) != bool(args.public_source_readers_sha256):
        parser.error("source reader receipt and its digest must be provided together")
    readers = ({"path": str(args.public_source_readers), "sha256": args.public_source_readers_sha256}
               if args.public_source_readers is not None else None)
    if args.plan and any(value is not None for value in (*required, args.minisign, args.secret_key, args.public_key, args.maintenance_gate_receipt, readers)):
        parser.error("--plan cannot be combined with output, verification, or signing arguments")
    if not args.plan and any(value is None for value in required):
        parser.error("preparation requires --output, --evidence, and --verifier")
    if not args.plan and args.online_source_manifest is not None:
        parser.error("--online-source-manifest is a --plan check; bind the source in prepare-signed-update.py")
    try:
        result = plan(args.candidate, notices_and_sources=args.notices_and_sources,
                      online_source_manifest=args.online_source_manifest) if args.plan else prepare(
            args.candidate, args.output, args.evidence, args.verifier,
            signer=args.minisign, key=args.secret_key, public_key=args.public_key,
            maintenance_gate_receipt=args.maintenance_gate_receipt, notices_and_sources=args.notices_and_sources,
            public_source_readers=readers)
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as error:
        parser.exit(2, f"{error}\n")
    print(json.dumps(result, indent=2, ensure_ascii=True))


if __name__ == "__main__":
    main()
