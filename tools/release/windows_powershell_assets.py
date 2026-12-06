"""Stage and validate the app-local PowerShell environment."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from core.shared.windows_powershell import ARCHIVE, NAME, SLOT, URL, VERSION
from tools.release.release_source_inputs import ROOT, digest_file, plain, read_json
from tools.release.windows_release_policy import requires_bundled_powershell


ID = "windows-powershell"


def pin() -> dict:
    value = read_json(ROOT / "architecture/windows_powershell_runtime.json")
    if value != {"schema_version": 1, "platform": "windows-x86_64", "version": VERSION,
                 "channel": "LTS", "license": "MIT", "archive_url": URL,
                 "archive": {"path": f"{SLOT}/{NAME}", "size_bytes": ARCHIVE.size, "sha256": ARCHIVE.sha256}}:
        raise ValueError("release.windows_powershell_pin_mismatch")
    return value


def _artifact(schema: int) -> dict:
    info = pin()
    archive = info["archive"]
    return {
        "id": ID, "kind": "optional_runtime", "profiles": ["cpu", "gpu_fp32", "gpu_fp16"],
        "version": info["version"], "license": info["license"], "redistribution": "approved",
        "compressed_size_bytes": archive["size_bytes"], "archive_sha256": archive["sha256"],
        "installed_size_bytes": archive["size_bytes"], "packaging_preference": "must_bundle",
        "source_urls": [info["archive_url"]], "depends_on": [],
        "guidance": ["The official PowerShell 7 Windows x64 LTS ZIP is preserved with its upstream license and notices. "
                     "YiChen uses an app-private copy; no system installation, PATH change, or runtime download."],
        "probe": {"kind": "locked_files", "files": [archive], "required_paths": [archive["path"]]},
        **({"startup_required": False} if schema == 2 else {}),
    }


def owns(path: str) -> bool:
    folded = path.casefold()
    return folded == SLOT or folded.startswith(SLOT + "/") or folded.rsplit("/", 1)[-1] == NAME.casefold()


def assert_inventory(manifest: dict, *, present: bool) -> None:
    slots = [path for path in manifest.get("runtime_directories", ()) if owns(path)]
    payload = [row for row in manifest.get("program_files", ())
               if owns(row["path"]) or row["sha256"] == ARCHIVE.sha256]
    if (slots != ([SLOT] if present else [])
            or payload != ([pin()["archive"]] if present else [])):
        raise ValueError("release.windows_powershell_sealed_inventory_mismatch")


def _verify(path: Path) -> None:
    if plain(path).stat().st_size != ARCHIVE.size or digest_file(path) != ARCHIVE.sha256:
        raise ValueError("release.windows_powershell_archive_mismatch")


def candidate_artifact(root: Path, schema: int, manifest: dict, *, sealed: bool) -> dict | None:
    slot = plain(root / SLOT)
    present = slot.exists()
    if present != (manifest.get("runtime_directories", ()).count(SLOT) == 1):
        raise ValueError("release.windows_powershell_slot_not_declared")
    if sealed:
        if not present and requires_bundled_powershell(manifest.get("version")):
            raise ValueError("release.windows_powershell_required")
        assert_inventory(manifest, present=present)
    if not present:
        return None  # Legacy candidate. New Windows builds always stage the slot.
    if {part.name for part in slot.iterdir()} != {NAME}:
        raise ValueError("release.windows_powershell_slot_invalid")
    _verify(slot / NAME)
    return _artifact(schema)


def admit_sealed_catalog(manifest: dict, catalog: dict, *, required: bool = False) -> None:
    matches = [item for item in catalog["artifacts"] if item["id"] == ID]
    if required and not matches:
        raise ValueError("release.windows_powershell_required")
    if matches and matches != [_artifact(2)]:
        raise ValueError("release.windows_powershell_catalog_invalid")
    if any(owns(row["path"]) for row in catalog.get("sources", ())):
        raise ValueError("release.windows_powershell_catalog_invalid")
    assert_inventory(manifest, present=bool(matches))


def stage(candidate: Path, source: Path) -> None:
    pin()
    source = plain(source.absolute())
    source_info = source.stat()
    if not source.is_file() or source_info.st_nlink != 1 or source_info.st_size != ARCHIVE.size:
        raise ValueError("release.windows_powershell_source_invalid")
    slot = plain(candidate.absolute() / SLOT)
    slot.mkdir(exist_ok=False)
    with source.open("rb") as stream, (slot / NAME).open("xb") as target:
        shutil.copyfileobj(stream, target, length=1024 * 1024)
    _verify(slot / NAME)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--source", required=True, type=Path)
    args = parser.parse_args()
    stage(args.candidate, args.source)


if __name__ == "__main__":
    main()
