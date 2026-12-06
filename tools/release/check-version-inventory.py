"""Compare sealed program manifests; optionally read only their named local program files."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import stat
import time

from release_source_inputs import HEX, _decode_json, digest_file, plain


MANIFEST = "yichen-release-manifest.json"
MAX_MANIFEST = 16 * 1024 * 1024
STABLE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
RESERVED = re.compile(r"(?i)(?:aux|con|conin\$|conout\$|nul|prn|(?:com|lpt)[1-9\u00b9\u00b2\u00b3])(?:\..*)?\Z")
PROTECTED = {"data", "resource-data", "identities", "user data", "runtime_state", ".r", "releases"}


@dataclass(frozen=True)
class Member:
    path: str
    size: int
    sha256: str


@dataclass(frozen=True)
class Inventory:
    root: Path
    version: str
    build_id: str
    digest: str
    files: dict[str, Member]


def version_key(version: str) -> tuple[int, ...]:
    match = STABLE.fullmatch(version)
    if not match:
        raise ValueError("a canonical stable version is required")
    return tuple(map(int, match.groups()))


def read_inventory(root: Path) -> Inventory:
    root = root.absolute()
    if ".." in root.parts or root.drive.startswith("\\\\") or not plain(root).is_dir():
        raise ValueError("an ordinary local program root is required")
    manifest = plain(root / MANIFEST)
    before = manifest.stat()
    if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= MAX_MANIFEST:
        raise ValueError("an ordinary bounded program manifest is required")
    with manifest.open("rb") as stream:
        raw = stream.read(MAX_MANIFEST + 1)
    after = plain(manifest).stat()
    if len(raw) != before.st_size or (before.st_dev, before.st_ino, before.st_mtime_ns, before.st_size) != (
        after.st_dev, after.st_ino, after.st_mtime_ns, after.st_size
    ):
        raise ValueError("manifest changed during read")
    value = _decode_json(raw)
    if not isinstance(value, dict) or value.get("schema_version") != 2 or value.get("platform") != "windows-x86_64":
        raise ValueError("an inventory-sealed Windows x64 manifest is required")
    version, build_id = value.get("version"), value.get("build_id")
    if not isinstance(version, str) or not isinstance(build_id, str) or not HEX.fullmatch(build_id):
        raise ValueError("missing release identity")
    version_key(version)
    files = {}
    for entry in value["program_files"]:
        name, size, digest = entry["path"], entry["size_bytes"], entry["sha256"]
        parts = name.split("/") if isinstance(name, str) else []
        if not parts or parts[0].casefold() in PROTECTED or name.casefold() == MANIFEST or any(
            not part or part in {".", ".."} or part.endswith((" ", ".")) or RESERVED.fullmatch(part)
            or any(ord(char) < 32 or char in '\\:<>"|?*' for char in part) for part in parts
        ):
            raise ValueError("unsafe non-program inventory member")
        key = name.casefold()
        if key in files or type(size) is not int or size < 0 or not isinstance(digest, str) or not HEX.fullmatch(digest):
            raise ValueError("invalid or duplicate program member")
        files[key] = Member(name, size, digest)
    if not files or any(any("/".join(key.split("/")[:i]) in files for i in range(1, len(key.split("/")))) for key in files):
        raise ValueError("empty or conflicting program inventory")
    return Inventory(root, version, build_id, hashlib.sha256(raw).hexdigest(), files)


def identity(inventory: Inventory) -> dict:
    return {"version": inventory.version, "build_id": inventory.build_id, "manifest_sha256": inventory.digest,
            "program_files": len(inventory.files), "program_bytes": sum(member.size for member in inventory.files.values())}


def report(current: Inventory, target: Inventory | None, verify: bool, show_paths: bool, summary_json: bool = False) -> int:
    def say(line: str) -> None:
        if not summary_json:
            print(line)

    result = {"scope": "sealed_program_members_only", "source": identity(current), "target": None,
              "actual_download_measured": False, "signature_verified": False, "verification": None}
    say(f"Current: {current.version} {current.build_id} (manifest SHA-256 {current.digest})")
    planned_bytes = 0
    if target is not None:
        if version_key(target.version) <= version_key(current.version):
            raise ValueError("upgrade comparison requires a higher target version; omit target for same-build repair")
        result["target"] = identity(target)
        say(f"Target: {target.version} {target.build_id} (manifest SHA-256 {target.digest})")
        reusable = {key: value for key, value in current.files.items() if target.files.get(key) == value}
        changed = {key: value for key, value in target.files.items() if key not in reusable}
        removed = current.files.keys() - target.files.keys()
        planned_bytes = sum(file.size for file in changed.values())
        result["comparison"] = {"unchanged_files": len(reusable), "unchanged_bytes": sum(file.size for file in reusable.values()),
                                "unchanged_under_models_paths_bytes": sum(file.size for file in reusable.values()
                                     if "models" in file.path.casefold().split("/")), "changed_or_new_files": len(changed),
                                "source_only_files": len(removed), "source_only_bytes": sum(current.files[key].size for key in removed),
                                "expected_range_payload_bytes_if_source_intact": planned_bytes}
        say(f"Upgrade: {len(reusable)} unchanged; {len(changed)} new/changed; {len(removed)} retired")
        say(f"Candidate network files: {planned_bytes} raw bytes before packing")
        if show_paths:
            for key, file in sorted(changed.items()):
                say(f"{'changed' if key in current.files else 'added'}: {file.path}")
            for key in sorted(removed):
                say("retired: " + current.files[key].path)
        check = reusable
    else:
        say(f"Same-build repair baseline: {len(current.files)} program files")
        check = current.files

    say("Read-only diagnostic; not a signature verification or an installation plan.")
    if not verify:
        say("Manifest comparison only. Local file bytes were not checked.")
        if summary_json:
            print(json.dumps(result, ensure_ascii=True))
        return 0
    counts = dict(verified=0, missing=0, damaged=0, unavailable=0)
    bytes_by_status = counts.copy()
    started = time.monotonic()
    for file in check.values():
        local = current.root.joinpath(*file.path.split("/"))
        try:
            if plain(local).stat().st_size != file.size:
                status = "damaged"
            elif digest_file(local) != file.sha256:
                status = "damaged"
            else:
                status = "verified"
        except FileNotFoundError:
            status = "missing"
        except (OSError, ValueError):
            status = "unavailable"
        counts[status] += 1
        bytes_by_status[status] += file.size
        if show_paths and status != "verified":
            say(f"{status}: {file.path}")
    say("Local: " + "; ".join(f"{label}={count}" for label, count in counts.items()))
    if summary_json:
        result["verification"] = {"scope": "all_source_files" if target is None else "reusable_source_files",
                                  "file_counts": counts, "sealed_bytes_by_status": bytes_by_status,
                                  "elapsed_ms": round((time.monotonic() - started) * 1000),
                                  "expected_range_payload_bytes": None if counts["unavailable"] else
                                      planned_bytes + bytes_by_status["missing"] + bytes_by_status["damaged"]}
        print(json.dumps(result, ensure_ascii=True))
    return int(counts["verified"] != len(check))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("current", type=Path, help="directory containing the current sealed program manifest")
    parser.add_argument("--target", type=Path, help="directory of an optional strictly higher sealed version")
    parser.add_argument("--verify-files", action="store_true", help="hash current program members (only reusable members for upgrade)")
    parser.add_argument("--list", action="store_true", help="print changed, retired or locally invalid paths")
    parser.add_argument("--summary-json", action="store_true", help="emit a structured, path-free measurement summary")
    parser.add_argument("--current-manifest-sha256", help="require the exact predecessor digest before reading any program file")
    args = parser.parse_args()
    if args.summary_json and args.list:
        parser.error("--summary-json and --list are separate outputs")
    try:
        current = read_inventory(args.current)
        if args.current_manifest_sha256 is not None and current.digest != args.current_manifest_sha256:
            raise ValueError("current manifest does not match the required exact SHA-256")
        target = read_inventory(args.target) if args.target is not None else None
        return report(current, target, args.verify_files, args.list, args.summary_json)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(2, f"Inventory check refused: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
