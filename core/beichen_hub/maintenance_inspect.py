"""Inert portable-upgrade reader. No runtime, database or credential activation."""
from __future__ import annotations

import json
import hashlib
import os
import re
import sqlite3
import sys
from contextlib import closing
from pathlib import Path, PureWindowsPath
from typing import Any

from .xingshi_graph.design_store import (
    WORKSPACE_LAYOUT_VERSION,
    XingshiDesignWorkspace,
)
from .memes.commands import compile_profile, validate_name


_EMPTY_MEME_SCOPE = "a07_empty_meme_catalog_schema_0_to_1"
_A07_BUILD_ID = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730"
_MAX_MEME_DATABASE_BYTES = 64 * 1024 * 1024
_LEGACY_MEME_COLUMNS = {
    "meta": ("singleton", "revision", "profile"),
    "categories": ("id", "name", "normalized_name", "enabled"),
    "tags": ("id", "name", "normalized_name", "enabled"),
    "items": ("id", "name", "category_id", "original_hash", "original_metadata", "small_hash", "small_metadata", "small_error", "enabled", "deleted"),
    "item_tags": ("item_id", "tag_id"),
    "selections": ("selection_key", "selector_json", "attachment_json", "tool_execution_id", "snapshot_request_id", "producer_run_id"),
}
_LEGACY_MEME_INDEXES = {"item_category", "item_original", "item_tag_lookup", "selection_snapshot_request"}


def _inside(root: Path, path: Path, *, must_exist: bool = True) -> Path:
    cursor = path
    while cursor != root:
        if cursor.is_symlink() or (cursor.exists() and getattr(cursor.lstat(), "st_file_attributes", 0) & 0x400):
            raise ValueError("maintenance.path_link_not_supported")
        if cursor == cursor.parent:
            raise ValueError("maintenance.path_outside_data")
        cursor = cursor.parent
    resolved = path.resolve(strict=must_exist)
    if not resolved.is_relative_to(root):
        raise ValueError("maintenance.path_outside_data")
    if resolved.is_file() and resolved.stat().st_nlink != 1:
        raise ValueError("maintenance.path_alias_not_supported")
    return resolved


def _read_bounded(path: Path, limit: int) -> bytes:
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("maintenance.meme_material_too_large")
    return data


def _readonly_meme_uri(path: Path | PureWindowsPath) -> str:
    """Encode an already boundary-checked local path, not a URI authority."""
    if isinstance(path, PureWindowsPath):
        path = PureWindowsPath(str(path).removeprefix("\\\\?\\"))
        if not path.is_absolute() or re.fullmatch(r"[A-Za-z]:", path.drive) is None:
            raise ValueError("maintenance.meme_catalog_path_invalid")
    if not path.is_absolute():
        raise ValueError("maintenance.meme_catalog_path_invalid")
    return path.as_uri() + "?mode=ro&immutable=1"


def _inspect_empty_meme_library(root: Path, person: str) -> dict[str, Any]:
    declared = root / "sidecars" / "beichen" / person / "meme_library" / "catalog.sqlite3"
    path = _inside(root, declared, must_exist=False)
    result = {"person_id": person, "path": declared.relative_to(root).as_posix()}
    for suffix in ("-wal", "-shm", "-journal"):
        companion = _inside(root, declared.with_name(declared.name + suffix), must_exist=False)
        if companion.exists():
            raise ValueError("maintenance.meme_sqlite_recovery_required")
    if not path.exists():
        return {**result, "status": "absent"}
    if not path.is_file():
        raise ValueError("maintenance.meme_catalog_path_invalid")
    data = _read_bounded(path, _MAX_MEME_DATABASE_BYTES)
    # Immutable is safe only for the cold, journal-free DELETE-mode predecessor.
    if len(data) < 100 or data[:16] != b"SQLite format 3\0" or data[18:20] != b"\x01\x01":
        raise ValueError("maintenance.meme_sqlite_recovery_required")
    with closing(sqlite3.connect(_readonly_meme_uri(path), uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if version != 0:
            raise ValueError("maintenance.meme_legacy_schema_required")
        objects = list(db.execute("SELECT name,type FROM sqlite_master WHERE name NOT GLOB 'sqlite_*'"))
        if {name for name, kind in objects if kind == "table"} != _LEGACY_MEME_COLUMNS.keys() or any(
            kind not in {"table", "index"} or (kind == "index" and name not in _LEGACY_MEME_INDEXES)
            for name, kind in objects
        ):
            raise ValueError("maintenance.meme_legacy_schema_invalid")
        for table, expected in _LEGACY_MEME_COLUMNS.items():
            columns = tuple(row[1] for row in db.execute(f"PRAGMA table_info({table})"))
            if columns != expected:
                raise ValueError("maintenance.meme_legacy_schema_invalid")
        items = db.execute("SELECT count(*) FROM items").fetchone()[0]
        item_tags = db.execute("SELECT count(*) FROM item_tags").fetchone()[0]
        if items != 0 or item_tags != 0:
            raise ValueError("maintenance.meme_legacy_library_not_empty")
        meta = db.execute("SELECT profile FROM meta WHERE singleton=1").fetchone()
        if meta is None or db.execute("SELECT count(*) FROM meta").fetchone()[0] != 1:
            raise ValueError("maintenance.meme_legacy_schema_invalid")
        try:
            profile = compile_profile(json.loads(meta[0]))
            validate_name("默认", profile)
        except (ValueError, TypeError) as error:
            raise ValueError("maintenance.meme_command_profile_conflict") from error
        if db.execute("PRAGMA quick_check(1)").fetchone()[0] != "ok":
            raise ValueError("maintenance.meme_legacy_schema_invalid")
    return {**result, "status": "empty_unversioned", "schema_version": version,
            "item_count": items, "item_tag_count": item_tags, "size_bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest()}


def _inspect_empty_meme_libraries(root: Path, people: list[str], catalog_path: Path, catalog_bytes: bytes) -> dict[str, Any]:
    reasons: set[str] = set()
    libraries = []
    beichen_root = _inside(root, root / "sidecars" / "beichen", must_exist=False)
    if beichen_root.exists():
        if not beichen_root.is_dir():
            raise ValueError("maintenance.meme_owner_root_invalid")
        entries = list(beichen_root.iterdir())
        if len(entries) > 1024:
            raise ValueError("maintenance.meme_owner_limit_exceeded")
        for entry in entries:
            owned = _inside(root, entry)
            if entry.name not in people and owned.is_dir():
                unknown = _inside(root, owned / "meme_library", must_exist=False)
                misplaced_catalog = _inside(root, owned / "catalog.sqlite3", must_exist=False)
                if unknown.exists() or (entry.name == "meme_library" and misplaced_catalog.exists()):
                    reasons.add("maintenance.meme_unknown_owner_library")
    misplaced = _inside(root, root / "meme_library", must_exist=False)
    if misplaced.exists():
        reasons.add("maintenance.meme_unknown_owner_library")
    for person in sorted(people):
        try:
            libraries.append(_inspect_empty_meme_library(root, person))
        except (OSError, sqlite3.Error, ValueError) as error:
            reason = str(error) if isinstance(error, ValueError) else "maintenance.meme_catalog_unreadable"
            reasons.add(reason)
            libraries.append({"person_id": person, "status": "rejected", "error_code": reason})
    return {"schema_version": 1, "scope": _EMPTY_MEME_SCOPE, "source_build_id": _A07_BUILD_ID,
            "source_schema_version": 0, "target_schema_version": 1,
            "identity_catalog": {"path": catalog_path.relative_to(root).as_posix(),
                                 "size_bytes": len(catalog_bytes), "sha256": hashlib.sha256(catalog_bytes).hexdigest()},
            "libraries": libraries, "supported": not reasons, "block_reasons": sorted(reasons)}


def inspect_data(data_root: Path, *, deferred_empty_memes: bool = False) -> dict[str, Any]:
    root = data_root.resolve(strict=True)
    if data_root.is_symlink() or getattr(data_root.lstat(), "st_file_attributes", 0) & 0x400 or not root.is_dir():
        raise ValueError("maintenance.data_root_invalid")
    catalog_path = root / "identities" / "catalog.json"
    catalog_path = _inside(root, catalog_path)
    if catalog_path.stat().st_size > 1024 * 1024:
        raise ValueError("maintenance.identity_catalog_too_large")
    catalog_bytes = _read_bounded(catalog_path, 1024 * 1024)
    catalog = json.loads(catalog_bytes)
    identities = catalog.get("identities")
    if not isinstance(identities, list) or len(identities) > 1024:
        raise ValueError("maintenance.identity_catalog_invalid")
    results = []
    reasons: set[str] = set()
    seen = set()
    for entry in identities:
        person = entry.get("person_id") if isinstance(entry, dict) else None
        if (
            not isinstance(person, str)
            or not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", person)
            or person in (".", "..")
            or person.casefold() in seen
        ):
            raise ValueError("maintenance.identity_catalog_invalid")
        seen.add(person.casefold())
        package = entry.get("package_path")
        if isinstance(package, str):
            # Inspect the declaration only; never resolve an outside copied catalog target.
            declared = os.path.normcase(os.path.normpath(package.removeprefix("\\\\?\\")))
            owned_root = os.path.normcase(os.path.normpath(str(root).removeprefix("\\\\?\\")))
            try:
                contained = os.path.isabs(declared) and os.path.commonpath((declared, owned_root)) == owned_root
            except ValueError:
                contained = False
            if not contained:
                reasons.add("maintenance.identity_catalog_requires_relocation")
        design = (
            root / "sidecars" / "beichen" / person / "runtime_state"
            / "beichen_hub" / "xingshi_design_workspace.json"
        )
        if design.exists():
            path = _inside(root, design)
            if path.stat().st_size > 32 * 1024 * 1024:
                raise ValueError("maintenance.design_material_too_large")
            try:
                result = XingshiDesignWorkspace(path).inspect_upgrade()
            except Exception as error:
                result = {
                    "supported": False,
                    "block_reasons": ["xingshi.upgrade.unsupported_design_material"],
                    "error_type": type(error).__name__,
                }
            results.append(result)
            reasons.update(result["block_reasons"])
    meme_evidence = None
    if deferred_empty_memes:
        meme_evidence = _inspect_empty_meme_libraries(root, [entry["person_id"] for entry in identities], catalog_path, catalog_bytes)
        reasons.update(meme_evidence["block_reasons"])
    report = {
        "schema_version": 1,
        "read_only": True,
        "supported": not reasons,
        "block_reasons": sorted(reasons),
        "supported_design_layout": WORKSPACE_LAYOUT_VERSION,
        "design_owners_checked": len(results),
        "design_results": results,
        "database_validation": "authenticated_owner_startup",
        "custom_sql_schema_matching_required": False,
    }
    if meme_evidence is not None:
        report["deferred_empty_meme_initialization"] = meme_evidence
    return report


def main(arguments: list[str]) -> int:
    try:
        if len(arguments) not in {1, 2} or (len(arguments) == 2 and arguments[1] != "--deferred-empty-memes-a07"):
            raise ValueError("maintenance.data_root_required")
        result = inspect_data(Path(arguments[0]), deferred_empty_memes=len(arguments) == 2)
    except Exception as error:
        result = {
            "schema_version": 1,
            "read_only": True,
            "supported": False,
            "block_reasons": [
                str(error) if isinstance(error, ValueError)
                else "maintenance.metadata_unreadable"
            ],
            "error_type": type(error).__name__,
        }
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 0 if result["supported"] else 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
