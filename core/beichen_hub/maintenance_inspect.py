"""Inert portable-upgrade reader. No runtime, database or credential activation."""
from __future__ import annotations

import json
import hashlib
import os
import re
import sqlite3
import stat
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
_IDENTITY_CATALOG_MISSING = "maintenance.identity_catalog_missing"
_IDENTITY_CATALOG_INVALID = "maintenance.identity_catalog_invalid"
_MAX_IDENTITY_CATALOG_BYTES = 1024 * 1024
_LOCAL_022_METADATA_UNREADABLE = "maintenance.local_021_to_022_owner_metadata_unreadable"


def _unlinked_metadata(path: Path) -> os.stat_result | None:
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(metadata.st_mode) or getattr(metadata, "st_file_attributes", 0) & 0x400:
        raise ValueError("maintenance.path_link_not_supported")
    return metadata


def _inside(root: Path, path: Path, *, must_exist: bool = True) -> Path:
    cursor = path
    while cursor != root:
        if cursor == cursor.parent:
            raise ValueError("maintenance.path_outside_data")
        _unlinked_metadata(cursor)
        cursor = cursor.parent
    resolved = path.resolve(strict=must_exist)
    if not resolved.is_relative_to(root):
        raise ValueError("maintenance.path_outside_data")
    if resolved.is_file() and resolved.stat().st_nlink != 1:
        raise ValueError("maintenance.path_alias_not_supported")
    return resolved


def _optional_directory(root: Path, relative: str) -> Path | None:
    path = root
    for member in relative.split("/"):
        path = path / member
        metadata = _unlinked_metadata(path)
        if metadata is None:
            return None
        if not stat.S_ISDIR(metadata.st_mode):
            raise ValueError(_IDENTITY_CATALOG_INVALID)
    return path


def _has_identity_material(root: Path, identities: Path | None) -> bool:
    if identities is not None:
        for entry in identities.iterdir():
            name = entry.name.casefold()
            if name == "catalog.json.mutation.lock":
                # The Windows registry leaves this empty file even after a read
                # before registration. It is not a registration or recovery record.
                metadata = _unlinked_metadata(entry)
                if metadata is None or not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1 or metadata.st_size:
                    raise ValueError(_IDENTITY_CATALOG_INVALID)
            elif name == "catalog.json.previous" or re.fullmatch(
                r"[0-9a-f]{64}|catalog\.json\.[0-9]+\.tmp|\.formal-[0-9a-f]{24}\.pending\.yid", name
            ):
                return True

    # Restrict absence checks to native owner names in their owned roots, not
    # arbitrary documents or shared startup caches under Data.
    for directory, id_length in (
        ("workspaces", 32), ("sidecars/beichen", 64),
        ("sidecars/beichen-control", 64), ("sidecars/llm-workbench", 64),
    ):
        location = _optional_directory(root, directory)
        if location is not None and any(
            re.fullmatch(r"[0-9a-f]{%d}" % id_length, entry.name.casefold()) for entry in location.iterdir()
        ):
            return True
    if _optional_directory(root, "postgres/cluster") is not None:
        return True
    server = _optional_directory(root, "servers/primary")
    return server is not None and any(
        _unlinked_metadata(server / name) is not None
        for name in ("server-runtime.json", "server-license.ysl", "server-license.ysl.next", "server-license.ysl.previous")
    )


def _read_identity_catalog(root: Path, *, require_catalog: bool) -> tuple[Path, bytes | None, list[Any]]:
    catalog_path = root / "identities" / "catalog.json"
    identities_root = _optional_directory(root, "identities")
    metadata = _unlinked_metadata(catalog_path) if identities_root is not None else None
    if metadata is None:
        if require_catalog or _has_identity_material(root, identities_root):
            raise ValueError(_IDENTITY_CATALOG_MISSING)
        return catalog_path, None, []
    if not stat.S_ISREG(metadata.st_mode):
        raise ValueError(_IDENTITY_CATALOG_INVALID)
    catalog_path = _inside(root, catalog_path)
    if metadata.st_size > _MAX_IDENTITY_CATALOG_BYTES:
        raise ValueError("maintenance.identity_catalog_too_large")
    catalog_bytes = _read_bounded(catalog_path, _MAX_IDENTITY_CATALOG_BYTES,
                                  too_large="maintenance.identity_catalog_too_large")
    try:
        catalog = json.loads(catalog_bytes)
    except (json.JSONDecodeError, UnicodeError) as error:
        raise ValueError(_IDENTITY_CATALOG_INVALID) from error
    identities = catalog.get("identities") if isinstance(catalog, dict) else None
    if not isinstance(identities, list) or len(identities) > 1024:
        raise ValueError(_IDENTITY_CATALOG_INVALID)
    return catalog_path, catalog_bytes, identities


def _read_bounded(path: Path, limit: int, *, too_large: str = "maintenance.meme_material_too_large") -> bytes:
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(too_large)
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


def _inspect_local_021_to_022(root: Path, people: list[str]) -> dict[str, Any]:
    """Check selected envelopes; the Beichen binary does not contain Workbench."""

    def unique_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(_LOCAL_022_METADATA_UNREADABLE)
            result[key] = value
        return result

    def invalid_constant(_: str) -> None:
        raise ValueError(_LOCAL_022_METADATA_UNREADABLE)

    def envelope(raw: bytes, revision: str, mappings: tuple[str, ...], *, required: bool = False) -> None:
        value = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_keys, parse_constant=invalid_constant)
        if type(value) is not dict:
            raise ValueError(_LOCAL_022_METADATA_UNREADABLE)
        version = value.get("version", None if required else 1)
        if type(version) is not int or version != 1:
            raise ValueError(_LOCAL_022_METADATA_UNREADABLE)
        number = value.get(revision, None if required else 0)
        if type(number) is not int or number < 0 or any(
                type(value.get(name, None if required else {})) is not dict for name in mappings):
            raise ValueError(_LOCAL_022_METADATA_UNREADABLE)

    def compaction(raw: bytes) -> None:
        value = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_keys, parse_constant=invalid_constant)
        if (type(value) is not dict or (value.keys() - {"max_output_tokens"}) != {"retain_percent", "revision"}
                or any(type(item) is not int or item <= 0 for item in value.values())):
            raise ValueError(_LOCAL_022_METADATA_UNREADABLE)

    checked = dict.fromkeys(("directory", "schedules", "plugin_catalog", "compaction"), 0)
    for person in people:
        workbench = root / "sidecars" / "llm-workbench" / person
        conversation = workbench / "conversation_framework"
        try:
            for name, declared, limit, parse in (
                ("directory", conversation / "directory.json", 32 * 1024 * 1024,
                 lambda raw: envelope(raw, "generation", ("projects", "sessions", "mutations", "permission_policies"))),
                ("schedules", conversation / "schedules.json", 64 * 1024 * 1024,
                 lambda raw: envelope(raw, "generation", ("schedules", "operations", "occurrences"), required=True)),
                ("plugin_catalog", workbench / "conversation_plugins" / "catalog.json", 8 * 1024 * 1024,
                 lambda raw: envelope(raw, "revision", ("entries", "selections", "receipts"))),
                ("compaction", conversation / "interactive-compaction.v1.json", 1024, compaction),
            ):
                path = _inside(root, declared, must_exist=False)
                metadata = _unlinked_metadata(path)
                if metadata is None:
                    continue
                if not stat.S_ISREG(metadata.st_mode):
                    raise ValueError(_LOCAL_022_METADATA_UNREADABLE)
                parse(_read_bounded(path, limit, too_large=_LOCAL_022_METADATA_UNREADABLE))
                checked[name] += 1
        except Exception as error:
            # Parser errors can embed private input. The installer receives only
            # the fixed failure code, never the original metadata or error text.
            raise ValueError(_LOCAL_022_METADATA_UNREADABLE) from error
    return {
        "schema_version": 1,
        "scope": "registered_owner_metadata_envelopes_only",
        "authenticated_owner_readback_performed": False,
        "checked_files": checked,
    }


def inspect_data(data_root: Path, *, deferred_empty_memes: bool = False,
                 local_021_to_022: bool = False) -> dict[str, Any]:
    if deferred_empty_memes and local_021_to_022:
        raise ValueError("maintenance.data_root_required")
    root = data_root.resolve(strict=True)
    if data_root.is_symlink() or getattr(data_root.lstat(), "st_file_attributes", 0) & 0x400 or not root.is_dir():
        raise ValueError("maintenance.data_root_invalid")
    catalog_path, catalog_bytes, identities = _read_identity_catalog(root, require_catalog=deferred_empty_memes)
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
            raise ValueError(_IDENTITY_CATALOG_INVALID)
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
        path = _inside(root, design, must_exist=False)
        if _unlinked_metadata(path) is not None:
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
        if catalog_bytes is None:
            raise ValueError(_IDENTITY_CATALOG_MISSING)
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
    if local_021_to_022:
        report["local_021_to_022"] = _inspect_local_021_to_022(root, [entry["person_id"] for entry in identities])
    return report


def main(arguments: list[str]) -> int:
    try:
        if len(arguments) not in {1, 2} or (len(arguments) == 2 and arguments[1] not in {
                "--deferred-empty-memes-a07", "--local-021-to-022"}):
            raise ValueError("maintenance.data_root_required")
        mode = arguments[1] if len(arguments) == 2 else None
        result = inspect_data(Path(arguments[0]), deferred_empty_memes=mode == "--deferred-empty-memes-a07",
                              local_021_to_022=mode == "--local-021-to-022")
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
