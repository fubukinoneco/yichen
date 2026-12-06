from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import sqlite3
import threading
import uuid
from collections import deque
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ..errors import HubRuntimeError
from .sqlite_database import SQLiteDatabase, sqlite_file_uri


_SHA256 = re.compile(r"^[0-9a-f]{64}$")
_PUBLICATION_FILES_SCHEMA = """
CREATE TABLE IF NOT EXISTS publication_files (
    file_id TEXT PRIMARY KEY,
    artifact_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    publication_token TEXT NOT NULL,
    relative_path TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'owned',
    byte_count INTEGER NOT NULL,
    trash_path TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS publication_file_tokens ON publication_files(publication_token);
CREATE INDEX IF NOT EXISTS publication_file_cleanup ON publication_files(state, file_id);
CREATE INDEX IF NOT EXISTS publication_file_artifacts ON publication_files(artifact_key);
"""
_SCHEMA = """
CREATE TABLE IF NOT EXISTS schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS families (
    family_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    formal_run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    authority_known INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'active',
    epoch INTEGER NOT NULL DEFAULT 0,
    probe_order INTEGER NOT NULL DEFAULT 0,
    completion_json TEXT
);
CREATE INDEX IF NOT EXISTS family_candidates ON families(state, probe_order, family_id);
CREATE TABLE IF NOT EXISTS bindings (
    binding_id TEXT PRIMARY KEY,
    family_id TEXT NOT NULL REFERENCES families(family_id),
    beichen_run_id TEXT NOT NULL UNIQUE,
    binding_json TEXT NOT NULL,
    trusted_json TEXT NOT NULL,
    continuation_source TEXT,
    authority_known INTEGER NOT NULL,
    registration_sha256 TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS binding_families ON bindings(family_id, binding_id);
CREATE TABLE IF NOT EXISTS family_probes (
    family_id TEXT PRIMARY KEY REFERENCES families(family_id),
    epoch INTEGER NOT NULL,
    binding_cursor TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS artifacts (
    artifact_key TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    paths_json TEXT NOT NULL,
    byte_count INTEGER NOT NULL DEFAULT 0,
    rebuildable INTEGER NOT NULL,
    state TEXT NOT NULL,
    eviction INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS artifact_states ON artifacts(state, rebuildable, artifact_key);
CREATE TABLE IF NOT EXISTS usages (
    binding_id TEXT NOT NULL REFERENCES bindings(binding_id),
    artifact_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    PRIMARY KEY(binding_id, artifact_key)
);
CREATE INDEX IF NOT EXISTS artifact_usages ON usages(artifact_key, binding_id);
CREATE TABLE IF NOT EXISTS dependencies (
    artifact_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    dependency_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    PRIMARY KEY(artifact_key, dependency_key)
);
CREATE INDEX IF NOT EXISTS artifact_dependencies ON dependencies(dependency_key, artifact_key);
CREATE TABLE IF NOT EXISTS publications (
    token TEXT PRIMARY KEY,
    binding_id TEXT NOT NULL REFERENCES bindings(binding_id),
    artifact_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    reserved_bytes INTEGER NOT NULL,
    declared_bytes INTEGER NOT NULL,
    prior_bytes INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS publication_artifacts ON publications(artifact_key);
CREATE TABLE IF NOT EXISTS publication_dependencies (
    token TEXT NOT NULL REFERENCES publications(token) ON DELETE CASCADE,
    dependency_key TEXT NOT NULL REFERENCES artifacts(artifact_key),
    PRIMARY KEY(token, dependency_key)
);
CREATE INDEX IF NOT EXISTS pending_dependency_roots ON publication_dependencies(dependency_key);
CREATE TABLE IF NOT EXISTS deletions (
    artifact_key TEXT PRIMARY KEY REFERENCES artifacts(artifact_key),
    source_path TEXT NOT NULL,
    trash_path TEXT NOT NULL,
    stage TEXT NOT NULL DEFAULT 'planned'
);
CREATE TABLE IF NOT EXISTS finalized_outcomes (
    ticket_sha256 TEXT PRIMARY KEY,
    beichen_run_id TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    file_signature_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS finalized_outcome_runs ON finalized_outcomes(beichen_run_id);
CREATE TABLE IF NOT EXISTS maintenance_cursors (
    name TEXT PRIMARY KEY,
    sequence INTEGER NOT NULL
);
""" + _PUBLICATION_FILES_SCHEMA
_TRUSTED_KEYS = (
    "formal_artifact_owner_id", "workspace_id", "formal_run_id", "formal_job_id",
    "formal_step_id", "formal_attempt", "formal_generation", "formal_input_sha256",
    "formal_reading_view_sha256", "formal_source_manifest_sha256",
    "formal_timezone_name", "formal_window_start_unix_ms",
    "formal_window_end_exclusive_unix_ms", "formal_supersedes_run_id",
    "formal_supersession_kind", "formal_source_fingerprint_sha256",
    "formal_target_journal_binding_sha256", "formal_continuation_binding_sha256",
    "formal_continuation_source_beichen_run_id",
)


class FormalArtifactLifecycleError(ValueError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


@dataclass(frozen=True)
class ArtifactRecoveryProtection:
    protected: bool
    unknown: bool = False
    reasons: tuple[str, ...] = ()


@dataclass(frozen=True)
class FormalArtifactPublication:
    staging_path: Path


def _json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)


def _digest(value: Any) -> str:
    return hashlib.sha256(_json(value).encode("utf-8")).hexdigest()


def _family_id(owner_id: str, workspace_id: str, formal_run_id: str, generation: int) -> str:
    return _digest([owner_id, workspace_id, formal_run_id, generation])


def _file_signature(path: Path) -> list[int]:
    stat = path.stat()
    return [stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns]


def _sync_directory(directory: Path) -> None:
    if os.name == "nt":
        return
    descriptor = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


class _ProcessFileOwner:
    def __init__(self, path: Path) -> None:
        self._file = path.open("a+b")
        try:
            if os.name == "nt":
                import msvcrt

                if path.stat().st_size == 0:
                    self._file.write(b"\0")
                    self._file.flush()
                self._file.seek(0)
                msvcrt.locking(self._file.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(self._file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except (OSError, IOError) as error:
            self._file.close()
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_catalog_owned") from error

    def close(self) -> None:
        try:
            if os.name == "nt":
                import msvcrt

                self._file.seek(0)
                msvcrt.locking(self._file.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl

                fcntl.flock(self._file.fileno(), fcntl.LOCK_UN)
        finally:
            self._file.close()


class _CatalogOwner:
    def __init__(self, directory: Path, maximum_bytes: int | None) -> None:
        self.directory = directory
        self.maximum_bytes = maximum_bytes
        self.lock = threading.RLock()
        self.io_lock = threading.Lock()
        self.drained = threading.Condition(self.lock)
        self.pins: dict[tuple[str, str], int] = {}
        self.pin_families: dict[tuple[str, str], str] = {}
        self.writers: dict[str, str] = {}
        self.references = 0
        self.closing = False
        self.failure: str | None = None
        self.diagnostics: deque[str] = deque(maxlen=64)
        self.wakeup: Callable[[], None] | None = None
        directory.mkdir(parents=True, exist_ok=True)
        for name in ("lifecycle.owner", "lifecycle.sqlite3"):
            path = directory / name
            if path.resolve().relative_to(directory).as_posix() != name or path.is_symlink():
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        self.process_owner = _ProcessFileOwner(directory / "lifecycle.owner")
        self.database = SQLiteDatabase(
            directory / "lifecycle.sqlite3",
            schema_name="formal_artifact_lifecycle", supported_schema_version=2,
            schema_sql=_SCHEMA, busy_timeout_ms=200,
            database_failed_code="xingshi.formal.artifact_catalog_unavailable",
            schema_unsupported_code="xingshi.formal.artifact_catalog_schema_unsupported",
            migrations={1: _PUBLICATION_FILES_SCHEMA + "\nALTER TABLE publications ADD COLUMN prior_bytes INTEGER NOT NULL DEFAULT 0;"},
        )
        try:
            legacy_staging = False
            if self.database.path.exists():
                with closing(sqlite3.connect(sqlite_file_uri(self.database.path) + "?mode=ro", uri=True)) as existing:
                    names = {row[0] for row in existing.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
                    required = {"schema_meta", "families", "bindings", "family_probes", "artifacts", "usages", "dependencies",
                        "publications", "publication_dependencies", "deletions", "finalized_outcomes", "maintenance_cursors"}
                    if not required <= names:
                        raise sqlite3.DatabaseError("an existing catalog has lost its schema")
                    version = existing.execute("SELECT value FROM schema_meta WHERE key='schema_version'").fetchone()
                    if version is None or version[0] not in {"1", "2"}:
                        raise sqlite3.DatabaseError("an existing catalog has an unsupported schema")
                    if version[0] == "2" and "publication_files" not in names:
                        raise sqlite3.DatabaseError("an existing catalog has lost its staging ownership")
                    legacy_staging = version[0] == "1"
            self.database.start()
            if legacy_staging:
                self.diagnostics.append("xingshi.formal.artifact_legacy_staging_unindexed")
            check = self.database.read_one("PRAGMA quick_check(1)")
            if check is None or check[0] != "ok":
                raise sqlite3.DatabaseError("catalog integrity check failed")
            # OS ownership, not elapsed time, proves the former publisher is gone.
            with self.database.transaction() as connection:
                connection.execute("""UPDATE artifacts SET state='staging_recovery'
                    WHERE rebuildable=1 AND EXISTS (
                        SELECT 1 FROM publications WHERE publications.artifact_key=artifacts.artifact_key)
                    AND EXISTS (SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key)""")
                connection.execute("UPDATE publication_files SET state='cleanup_pending' WHERE state='owned'")
                connection.execute("DELETE FROM publications")
                connection.execute("""UPDATE artifacts SET state='ready'
                    WHERE state='publishing' AND EXISTS (
                        SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key)""")
                connection.execute("""UPDATE artifacts SET state='orphan'
                    WHERE state='publishing' AND NOT EXISTS (
                        SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key)""")
        except (sqlite3.Error, HubRuntimeError):
            self.fail("xingshi.formal.artifact_catalog_unavailable")

    def fail(self, code: str) -> None:
        self.failure = code
        self.diagnostics.append(code)

    def require_open(self) -> None:
        if self.failure is not None:
            raise FormalArtifactLifecycleError(self.failure)
        if self.closing:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_catalog_closing")

    @contextmanager
    def transaction(self, *, inflight: bool = False) -> Iterator[sqlite3.Connection]:
        if not inflight:
            self.require_open()
        elif self.failure is not None:
            raise FormalArtifactLifecycleError(self.failure)
        try:
            with self.database.transaction() as connection:
                yield connection
        except (sqlite3.Error, HubRuntimeError) as error:
            self.fail("xingshi.formal.artifact_catalog_unavailable")
            raise FormalArtifactLifecycleError(self.failure) from error

    def close(self) -> None:
        with self.lock:
            self.closing = True
            while self.pins or self.writers:
                self.drained.wait()
        # A recorded rename may be outside the SQL lock. Keep process ownership
        # until that filesystem step has stopped as well.
        with self.io_lock, self.lock:
            try:
                self.database.stop(checkpoint=self.failure is None)
            finally:
                self.process_owner.close()


_OWNERS_LOCK = threading.RLock()
_OWNERS: dict[str, _CatalogOwner] = {}


class FormalArtifactLifecycle:
    """Exclusive, shared-in-process catalog for disposable formal materials."""

    def __init__(self, directory: str | Path, *, max_bytes: int | None = None) -> None:
        if max_bytes is not None and (isinstance(max_bytes, bool) or max_bytes <= 0):
            raise ValueError("a material capacity must be positive")
        self.directory = Path(directory).resolve()
        self.path = self.directory / "lifecycle.sqlite3"
        self._registry_key = os.path.normcase(str(self.directory))
        self._closed = False
        with _OWNERS_LOCK:
            owner = _OWNERS.get(self._registry_key)
            if owner is None:
                owner = _CatalogOwner(self.directory, max_bytes)
                _OWNERS[self._registry_key] = owner
            elif owner.maximum_bytes != max_bytes:
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_capacity_owner_conflict")
            owner.references += 1
            self._owner = owner

    def _require_open(self) -> _CatalogOwner:
        if self._closed:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_catalog_closed")
        self._owner.require_open()
        return self._owner

    def close(self) -> None:
        with _OWNERS_LOCK:
            if self._closed:
                return
            self._closed = True
            owner = self._owner
            owner.references -= 1
            if owner.references == 0:
                try:
                    owner.close()
                finally:
                    _OWNERS.pop(self._registry_key, None)

    def set_maintenance_wakeup(self, callback: Callable[[], None] | None) -> None:
        with self._owner.lock:
            self._owner.wakeup = callback

    def diagnostics(self) -> tuple[str, ...]:
        with self._owner.lock:
            return tuple(self._owner.diagnostics)

    def note_legacy_unowned(self) -> None:
        with self._owner.lock:
            code = "xingshi.formal.artifact_legacy_dependencies_unknown"
            if code not in self._owner.diagnostics:
                self._owner.diagnostics.append(code)

    def _paths(self, artifact_key: str, kind: str, paths: Sequence[str | Path]) -> tuple[str, ...]:
        prefix, separator, digest = artifact_key.partition(":")
        expected = {
            ("view", "reading_index"): f"reading_indexes/{digest}.sqlite3",
            ("content", "tool_result_blob"): f"tool_results/blobs/{digest}.json",
            ("manifest", "tool_result_manifest"): f"tool_results/manifests/{digest}.json",
        }.get((prefix, kind))
        if not separator or not _SHA256.fullmatch(digest) or expected is None or len(paths) != 1:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        candidate = Path(paths[0])
        if not candidate.is_absolute():
            candidate = self.directory / candidate
        try:
            relative = candidate.resolve().relative_to(self.directory).as_posix()
        except (ValueError, OSError) as error:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid") from error
        if relative != expected or candidate.is_symlink():
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        return (relative,)

    def _publication_paths(self, artifact_key: str, kind: str, final_path: str, token: str) -> dict[str, str]:
        if not re.fullmatch(r"[0-9a-f]{32}", token):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        self._paths(artifact_key, kind, (final_path,))
        final = Path(final_path)
        temporary = final.with_name(f".{final.name}.{token}.tmp").as_posix()
        paths = {"stage": temporary}
        if kind == "reading_index":
            paths.update(stage_journal=f"{temporary}-journal", final_journal=f"{final_path}-journal")
        for relative in paths.values():
            candidate = self.directory / relative
            if candidate.resolve().relative_to(self.directory).as_posix() != relative or candidate.is_symlink():
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        return paths

    def _register_publication_files(self, connection: sqlite3.Connection, token: str,
                                    artifact_key: str, kind: str, final_path: str,
                                    declared_bytes: int) -> FormalArtifactPublication:
        paths = self._publication_paths(artifact_key, kind, final_path, token)
        for role, relative in paths.items():
            previous = connection.execute("SELECT * FROM publication_files WHERE relative_path=?", (relative,)).fetchone()
            if previous is not None:
                if (previous["state"] == "cleanup_pending" and not (self.directory / relative).exists()
                        and not (self.directory / previous["trash_path"]).exists()):
                    connection.execute("DELETE FROM publication_files WHERE file_id=?", (previous["file_id"],))
                else:
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_staging_recovery_required")
            if (self.directory / relative).exists():
                self._owner.diagnostics.append("xingshi.formal.artifact_staging_unowned")
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_staging_unowned")
            connection.execute("""INSERT INTO publication_files (
                file_id,artifact_key,publication_token,relative_path,role,byte_count,trash_path)
                VALUES (?,?,?,?,?,?,?)""", (f"{token}:{role}", artifact_key, token, relative, role,
                declared_bytes, f"lifecycle_trash/{uuid.uuid4().hex}.trash"))
        return FormalArtifactPublication(self.directory / paths["stage"])

    def _publication_file_sizes(self, token: str) -> dict[str, int | None]:
        owner = self._owner
        with owner.lock, owner.transaction(inflight=True) as connection:
            files = connection.execute("""SELECT publication_files.*,artifacts.kind,artifacts.paths_json
                FROM publication_files JOIN artifacts USING(artifact_key) WHERE publication_token=?""", (token,)).fetchall()
        sizes = {}
        for row in files:
            paths = self._publication_paths(row["artifact_key"], row["kind"], json.loads(row["paths_json"])[0], token)
            if paths.get(row["role"]) != row["relative_path"]:
                owner.fail("xingshi.formal.artifact_catalog_unavailable")
                raise FormalArtifactLifecycleError(owner.failure)
            path = self.directory / row["relative_path"]
            sizes[row["file_id"]] = path.stat().st_size if path.exists() else None
        return sizes

    @staticmethod
    def _settle_publication_files(connection: sqlite3.Connection, sizes: Mapping[str, int | None]) -> None:
        for file_id, size in sizes.items():
            if size is None:
                connection.execute("DELETE FROM publication_files WHERE file_id=?", (file_id,))
            else:
                connection.execute("UPDATE publication_files SET state='cleanup_pending',byte_count=? WHERE file_id=?", (size, file_id))

    @staticmethod
    def _binding_identity(binding: Mapping[str, Any]) -> tuple[str, str]:
        run_id = binding.get("beichen_run_id")
        if not isinstance(run_id, str) or not run_id or len(run_id) > 160:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_invalid")
        encoded = _json(dict(binding))
        if len(encoded.encode("utf-8")) > 16_384:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_invalid")
        return run_id, encoded

    def register_binding(self, binding: Mapping[str, Any], trusted_metadata: Mapping[str, Any]) -> None:
        run_id, encoded = self._binding_identity(binding)
        trusted = {key: trusted_metadata[key] for key in _TRUSTED_KEYS if key in trusted_metadata}
        trusted_json = _json(trusted)
        if len(trusted_json.encode("utf-8")) > 16_384:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_invalid")
        owner_id = trusted.get("formal_artifact_owner_id", "")
        workspace_id = trusted.get("workspace_id", "")
        formal_run_id = trusted.get("formal_run_id", binding.get("formal_run_id", ""))
        generation = trusted.get("formal_generation", 0)
        known = (
            all(isinstance(value, str) and 0 < len(value) <= 160
                for value in (owner_id, workspace_id, formal_run_id))
            and isinstance(generation, int) and not isinstance(generation, bool) and generation > 0
        )
        family_id = _family_id(owner_id, workspace_id, formal_run_id, generation) if known else _digest(["unknown", run_id])
        parent = trusted.get("formal_continuation_source_beichen_run_id")
        if parent is not None and (not isinstance(parent, str) or not parent or len(parent) > 160 or parent == run_id):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_invalid")
        if parent is not None and (not isinstance(trusted.get("formal_continuation_binding_sha256"), str)
                or not _SHA256.fullmatch(trusted["formal_continuation_binding_sha256"])):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_invalid")
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            previous = connection.execute("SELECT bindings.*,families.state AS family_state FROM bindings JOIN families USING(family_id) WHERE beichen_run_id=?", (run_id,)).fetchone()
            if previous is not None:
                if previous["registration_sha256"] != _digest([encoded, trusted_json]):
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_conflict")
                return
            family = connection.execute("SELECT * FROM families WHERE family_id=?", (family_id,)).fetchone()
            if family is not None and family["state"] != "active":
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_family_closed")
            if parent is not None:
                source = connection.execute("SELECT family_id,trusted_json,binding_json FROM bindings WHERE beichen_run_id=?", (parent,)).fetchone()
                if source is None:
                    known = False
                else:
                    source_binding = json.loads(source["binding_json"])
                    if (source["family_id"] != family_id
                            or json.loads(source["trusted_json"]).get("formal_continuation_binding_sha256") != trusted.get("formal_continuation_binding_sha256")
                            or any(source_binding.get(key) != binding.get(key) for key in (
                                "formal_run_id", "formal_job_id", "formal_step_id",
                                "formal_reading_view_sha256", "formal_source_manifest_sha256"))):
                        raise FormalArtifactLifecycleError("xingshi.formal.artifact_continuation_conflict")
            connection.execute("""INSERT OR IGNORE INTO families (
                family_id,owner_id,workspace_id,formal_run_id,generation,authority_known)
                VALUES (?,?,?,?,?,?)""", (family_id, owner_id if isinstance(owner_id, str) else "",
                workspace_id if isinstance(workspace_id, str) else "", formal_run_id if isinstance(formal_run_id, str) else "",
                generation if isinstance(generation, int) and not isinstance(generation, bool) else 0, int(known)))
            connection.execute("""INSERT INTO bindings (
                binding_id,family_id,beichen_run_id,binding_json,trusted_json,continuation_source,authority_known,registration_sha256)
                VALUES (?,?,?,?,?,?,?,?)""", (run_id, family_id, run_id, encoded, trusted_json, parent, int(known), _digest([encoded, trusted_json])))
            connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (family_id,))
            if not known:
                owner.diagnostics.append("xingshi.formal.artifact_legacy_authority_unknown")

    def _registered(self, connection: sqlite3.Connection, binding: Mapping[str, Any]) -> sqlite3.Row:
        run_id, encoded = self._binding_identity(binding)
        row = connection.execute("""SELECT bindings.*,families.state AS family_state
            FROM bindings JOIN families USING(family_id) WHERE beichen_run_id=?""", (run_id,)).fetchone()
        if row is None:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_unregistered")
        if row["family_state"] == "retired":
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_family_closed")
        if row["registration_sha256"] != _digest([row["binding_json"], row["trusted_json"]]):
            self._owner.fail("xingshi.formal.artifact_catalog_unavailable")
            raise FormalArtifactLifecycleError(self._owner.failure)
        if row["binding_json"] != encoded:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_binding_unregistered")
        return row

    @contextmanager
    def admit_read(self, binding: Mapping[str, Any]) -> Iterator[None]:
        """Fence legacy, noncollectible material reads without inventing ownership."""
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            registered = self._registered(connection, binding)
            key = (registered["binding_id"], "")
            owner.pins[key] = owner.pins.get(key, 0) + 1
            owner.pin_families[key] = registered["family_id"]
            connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (registered["family_id"],))
        try:
            yield
        finally:
            with owner.lock:
                count = owner.pins[key] - 1
                if count:
                    owner.pins[key] = count
                else:
                    owner.pins.pop(key)
                    owner.pin_families.pop(key)
                owner.drained.notify_all()

    @contextmanager
    def pin(self, binding: Mapping[str, Any], artifact_key: str) -> Iterator[None]:
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            registered = self._registered(connection, binding)
            artifact = connection.execute("""SELECT artifacts.* FROM artifacts JOIN usages USING(artifact_key)
                WHERE usages.binding_id=? AND artifact_key=?""", (registered["binding_id"], artifact_key)).fetchone()
            if artifact is None:
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_usage_missing")
            if artifact["state"] == "evicted":
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_evicted")
            if artifact["state"] != "ready":
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_unavailable")
            key = (registered["binding_id"], artifact_key)
            owner.pins[key] = owner.pins.get(key, 0) + 1
            owner.pin_families[key] = registered["family_id"]
            connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (registered["family_id"],))
        try:
            yield
        finally:
            with owner.lock:
                count = owner.pins[key] - 1
                if count:
                    owner.pins[key] = count
                else:
                    owner.pins.pop(key)
                    owner.pin_families.pop(key)
                owner.drained.notify_all()

    def _capacity_available(self, connection: sqlite3.Connection, extra: int) -> bool:
        reserved = int(connection.execute("SELECT coalesce(sum(reserved_bytes),0) FROM publications").fetchone()[0])
        if self._owner.maximum_bytes is not None:
            used = int(connection.execute("SELECT coalesce(sum(byte_count),0) FROM artifacts").fetchone()[0])
            used += int(connection.execute("""SELECT coalesce(sum(byte_count),0) FROM publication_files
                WHERE NOT EXISTS (SELECT 1 FROM publications WHERE publications.token=publication_files.publication_token)""").fetchone()[0])
            if used + reserved + extra > self._owner.maximum_bytes:
                return False
        # Disk free already excludes bytes written into a pending stage/journal.
        # Hold only each publisher's remaining, not its already occupied, bytes.
        remaining = 0
        for publication in connection.execute("""SELECT publications.*,artifacts.kind,artifacts.paths_json
            FROM publications JOIN artifacts USING(artifact_key)""").fetchall():
            final_path = json.loads(publication["paths_json"])[0]
            self._paths(publication["artifact_key"], publication["kind"], (final_path,))
            final = self.directory / final_path
            spent = max(0, (final.stat().st_size if final.exists() else 0) - publication["prior_bytes"])
            paths = self._publication_paths(publication["artifact_key"], publication["kind"], final_path, publication["token"])
            for relative in paths.values():
                path = self.directory / relative
                try:
                    spent += path.stat().st_size
                except FileNotFoundError:
                    # A live publisher may replace its stage or remove its journal.
                    pass
            remaining += max(0, publication["reserved_bytes"] - spent)
        return extra + remaining <= shutil.disk_usage(self.directory).free

    @contextmanager
    def publish(self, binding: Mapping[str, Any], artifact_key: str, kind: str,
                paths: Sequence[str | Path], bytes: int, rebuildable: bool,
                dependencies: Sequence[str] = (), *, sqlite_write: bool = False) -> Iterator[FormalArtifactPublication]:
        relative_paths = self._paths(artifact_key, kind, paths)
        if (isinstance(bytes, bool) or not isinstance(bytes, int) or bytes < 0
                or not isinstance(rebuildable, bool) or rebuildable != (kind == "reading_index")
                or len(dependencies) > 8 or artifact_key in dependencies
                or not isinstance(sqlite_write, bool) or (sqlite_write and kind != "reading_index")):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_publication_invalid")
        dependencies = tuple(sorted(set(dependencies)))
        if kind == "tool_result_manifest" and (len(dependencies) != 1 or not dependencies[0].startswith("content:")):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_dependency_invalid")
        if kind != "tool_result_manifest" and dependencies:
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_dependency_invalid")
        owner = self._require_open()
        token = uuid.uuid4().hex
        # Pressure may evict only bounded, rebuildable, unpinned cache here.
        # Recovery-root probes remain exclusively on background maintenance.
        for attempt in range(2):
            with owner.lock, owner.transaction() as connection:
                registered = self._registered(connection, binding)
                if registered["family_state"] != "active":
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_family_closed")
                artifact = connection.execute("SELECT * FROM artifacts WHERE artifact_key=?", (artifact_key,)).fetchone()
                if artifact is not None:
                    if (artifact["kind"] != kind or artifact["paths_json"] != _json(relative_paths)
                            or bool(artifact["rebuildable"]) != rebuildable):
                        raise FormalArtifactLifecycleError("xingshi.formal.artifact_identity_conflict")
                    if artifact["state"] not in {"ready", "evicted"}:
                        raise FormalArtifactLifecycleError("xingshi.formal.artifact_publication_busy")
                    old_dependencies = tuple(row[0] for row in connection.execute(
                        "SELECT dependency_key FROM dependencies WHERE artifact_key=? ORDER BY dependency_key", (artifact_key,)))
                    if old_dependencies != dependencies:
                        raise FormalArtifactLifecycleError("xingshi.formal.artifact_dependency_invalid")
                if artifact_key in owner.writers:
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_publication_busy")
                prior_bytes = int(artifact["byte_count"]) if artifact is not None else 0
                reservation = bytes if sqlite_write else max(0, bytes - prior_bytes)
                available = self._capacity_available(connection, reservation)
                if available:
                    for dependency in dependencies:
                        root = connection.execute("""SELECT artifacts.state FROM artifacts JOIN usages USING(artifact_key)
                            WHERE binding_id=? AND artifact_key=?""", (registered["binding_id"], dependency)).fetchone()
                        if root is None or root["state"] != "ready":
                            raise FormalArtifactLifecycleError("xingshi.formal.artifact_dependency_invalid")
                    connection.execute("""INSERT OR IGNORE INTO artifacts (
                        artifact_key,kind,paths_json,rebuildable,state) VALUES (?,?,?,?, 'publishing')""",
                        (artifact_key, kind, _json(relative_paths), int(rebuildable)))
                    connection.execute("UPDATE artifacts SET state='publishing' WHERE artifact_key=? AND state='evicted'", (artifact_key,))
                    connection.execute("INSERT INTO publications VALUES (?,?,?,?,?,?)",
                        (token, registered["binding_id"], artifact_key, reservation, bytes, prior_bytes))
                    publication_context = self._register_publication_files(connection, token,
                        artifact_key, kind, relative_paths[0], bytes)
                    connection.executemany("INSERT INTO publication_dependencies VALUES (?,?)", [(token, key) for key in dependencies])
                    connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (registered["family_id"],))
                    owner.writers[artifact_key] = token
                    break
            if attempt == 0:
                self.evict_derived(max_files=8, max_bytes=max(bytes, 32 * 1024 * 1024), exclude=(artifact_key,))
        else:
            with owner.lock:
                owner.diagnostics.append("xingshi.formal.artifact_capacity_backpressure")
                if owner.wakeup is not None:
                    owner.wakeup()
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_capacity_backpressure")
        try:
            yield publication_context
            actual_bytes = 0
            for relative in relative_paths:
                path = self.directory / relative
                self._paths(artifact_key, kind, (path,))
                # Keep a writable, nontruncating handle for Windows fsync.
                with path.open("r+b") as stream:
                    os.fsync(stream.fileno())
                actual_bytes += path.stat().st_size
                _sync_directory(path.parent)
            file_sizes = self._publication_file_sizes(token)
            if file_sizes.get(f"{token}:final_journal") is not None:
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_index_recovery_required")
            with owner.lock, owner.transaction(inflight=True) as connection:
                publication = connection.execute("SELECT * FROM publications WHERE token=?", (token,)).fetchone()
                if publication is None:
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_publication_lost")
                connection.execute("UPDATE artifacts SET state='ready',byte_count=?,eviction=0 WHERE artifact_key=?", (actual_bytes, artifact_key))
                connection.execute("INSERT OR IGNORE INTO usages VALUES (?,?)", (registered["binding_id"], artifact_key))
                connection.executemany("INSERT OR IGNORE INTO dependencies VALUES (?,?)", [(artifact_key, key) for key in dependencies])
                self._settle_publication_files(connection, file_sizes)
                connection.execute("DELETE FROM publications WHERE token=?", (token,))
                connection.execute("UPDATE families SET epoch=epoch+1 WHERE family_id=?", (registered["family_id"],))
            if actual_bytes > bytes:
                # The staged content is real and tracked even when its caller's
                # reservation was wrong. Never report this as no-effect/rollback.
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_publication_budget_exceeded")
        except BaseException:
            if owner.failure is None:
                file_sizes = self._publication_file_sizes(token)
                with owner.lock, owner.transaction(inflight=True) as connection:
                    pending = connection.execute("SELECT 1 FROM publications WHERE token=?", (token,)).fetchone()
                    if pending is not None:
                        physical_bytes = sum((self.directory / path).stat().st_size
                            for path in relative_paths if (self.directory / path).is_file())
                        connection.execute("UPDATE artifacts SET byte_count=? WHERE artifact_key=?", (physical_bytes, artifact_key))
                        connection.execute("""UPDATE artifacts SET state=CASE WHEN EXISTS (
                            SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key)
                            THEN 'ready' ELSE 'orphan' END WHERE artifact_key=?""", (artifact_key,))
                        if file_sizes.get(f"{token}:final_journal") is not None:
                            connection.execute("""UPDATE artifacts SET state='staging_recovery'
                                WHERE artifact_key=? AND rebuildable=1 AND EXISTS (
                                    SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key)""", (artifact_key,))
                        self._settle_publication_files(connection, file_sizes)
                        connection.execute("DELETE FROM publications WHERE token=?", (token,))
            raise
        finally:
            with owner.lock:
                owner.writers.pop(artifact_key, None)
                owner.drained.notify_all()
                if owner.wakeup is not None:
                    owner.wakeup()

    def _outcome_path(self, ticket: str) -> Path:
        if not _SHA256.fullmatch(ticket):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_outcome_invalid")
        path = self.directory / "outcomes" / f"{ticket}.json"
        if path.resolve().relative_to(self.directory).as_posix() != f"outcomes/{ticket}.json" or path.is_symlink():
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
        return path

    def record_finalized_outcome(self, job_ref: Mapping[str, Any], outcome: Mapping[str, Any],
                                 path: str | Path) -> None:
        """Index an existing final sidecar ACK; it is never host-commit evidence."""
        ticket = _digest(dict(job_ref))
        expected_path = self._outcome_path(ticket)
        if Path(path).resolve() != expected_path.resolve():
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_outcome_invalid")
        keys = ("job_id", "step_id", "attempt", "beichen_run_id", "input_sha256")
        if any(outcome.get(key) != job_ref.get(key) for key in keys):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_outcome_invalid")
        acknowledgement = outcome.get("response_outbox")
        if (not isinstance(acknowledgement, Mapping) or acknowledgement.get("status") != "delivered"
                or not isinstance(acknowledgement.get("response_id"), str)
                or acknowledgement.get("response_id") != outcome.get("response_id")):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_outcome_unacknowledged")
        metadata = {key: job_ref[key] for key in keys}
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            registered = connection.execute("SELECT families.state FROM bindings JOIN families USING(family_id) WHERE beichen_run_id=?", (job_ref["beichen_run_id"],)).fetchone()
            if registered is None or registered["state"] == "retired":
                return
        metadata.update(valid=True, response_id=acknowledgement["response_id"], content_sha256=_digest(dict(outcome)))
        signature = _file_signature(expected_path)
        with owner.lock, owner.transaction() as connection:
            registered = connection.execute("SELECT families.state FROM bindings JOIN families USING(family_id) WHERE beichen_run_id=?", (job_ref["beichen_run_id"],)).fetchone()
            if registered is None or registered["state"] == "retired":
                return
            connection.execute("""INSERT INTO finalized_outcomes VALUES (?,?,?,?)
                ON CONFLICT(ticket_sha256) DO UPDATE SET metadata_json=excluded.metadata_json,
                    file_signature_json=excluded.file_signature_json""", (ticket, job_ref["beichen_run_id"], _json(metadata), _json(signature)))

    def finalized_outcome_is_valid(self, job_ref: Mapping[str, Any], *, repair_budget_bytes: int = 0) -> bool:
        ticket = _digest(dict(job_ref))
        path = self._outcome_path(ticket)
        if not path.is_file():
            return False
        signature = _file_signature(path)
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            proof = connection.execute("SELECT * FROM finalized_outcomes WHERE ticket_sha256=?", (ticket,)).fetchone()
        if proof is not None and json.loads(proof["file_signature_json"]) == signature:
            metadata = json.loads(proof["metadata_json"])
            return metadata.get("valid") is True and all(metadata.get(key) == job_ref.get(key)
                for key in ("job_id", "step_id", "attempt", "beichen_run_id", "input_sha256"))
        if proof is not None:
            # A previously proved file changing is corruption, not a new ACK.
            return False
        if signature[2] > repair_budget_bytes:
            return False
        try:
            with path.open("r", encoding="utf-8") as stream:
                outcome = json.load(stream)
            if signature != _file_signature(path) or not isinstance(outcome, dict):
                return False
            self.record_finalized_outcome(job_ref, outcome, path)
            return True
        except (ValueError, OSError):
            # Cache this exact failed version. Do not repeatedly decode a damaged
            # or legacy large response every time its family is examined.
            with owner.lock, owner.transaction() as connection:
                connection.execute("INSERT OR IGNORE INTO finalized_outcomes VALUES (?,?,?,?)",
                    (ticket, job_ref["beichen_run_id"], _json({"valid": False}), _json(signature)))
            return False

    def record_completion(self, evidence: Mapping[str, Any]) -> bool:
        """Only an already admitted, durable task-boundary receipt calls this port."""
        if (evidence.get("kind") != "task_boundary_end" or evidence.get("history_ready") is not True
                or evidence.get("state") not in {"completed", "completed_noop"}
                or evidence.get("commit_observation") != "completion_receipt"):
            return False
        owner_id = evidence.get("owner_id")
        workspace_id = evidence.get("database_workspace_id")
        formal_run_id = evidence.get("formal_run_id")
        generation = evidence.get("generation")
        receipt_id, result_sha256, outcome_id = (evidence.get(key) for key in ("receipt_id", "result_sha256", "outcome_id"))
        if (not all(isinstance(value, str) and 0 < len(value) <= 160 for value in (owner_id, workspace_id, formal_run_id, receipt_id))
                or not isinstance(generation, int) or isinstance(generation, bool) or generation <= 0
                or not isinstance(result_sha256, str) or not _SHA256.fullmatch(result_sha256)
                or outcome_id != hashlib.sha256(f"receipt\0{receipt_id}\0{result_sha256}".encode("utf-8")).hexdigest()):
            raise FormalArtifactLifecycleError("xingshi.formal.artifact_completion_invalid")
        completion = {key: evidence[key] for key in (
            "owner_id", "database_workspace_id", "formal_run_id", "generation", "receipt_id", "result_sha256", "outcome_id")}
        family_id = _family_id(owner_id, workspace_id, formal_run_id, generation)
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            family = connection.execute("SELECT * FROM families WHERE family_id=?", (family_id,)).fetchone()
            encoded = _json(completion)
            if family is not None and family["completion_json"] is not None:
                previous = json.loads(family["completion_json"])
                if any(previous.get(key) != completion[key] for key in ("receipt_id", "result_sha256", "outcome_id")):
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_completion_conflict")
                return False
            connection.execute("""INSERT OR IGNORE INTO families (
                family_id,owner_id,workspace_id,formal_run_id,generation,authority_known)
                VALUES (?,?,?,?,?,1)""", (family_id, owner_id, workspace_id, formal_run_id, generation))
            connection.execute("UPDATE families SET state='closing',completion_json=?,epoch=epoch+1 WHERE family_id=?", (encoded, family_id))
        if owner.wakeup is not None:
            owner.wakeup()
        return True

    def cursor(self, name: str) -> int:
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            row = connection.execute("SELECT sequence FROM maintenance_cursors WHERE name=?", (name,)).fetchone()
            return int(row[0]) if row is not None else 0

    def advance_cursor(self, name: str, sequence: int) -> None:
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            connection.execute("""INSERT INTO maintenance_cursors VALUES (?,?)
                ON CONFLICT(name) DO UPDATE SET sequence=max(sequence,excluded.sequence)""", (name, sequence))

    def related_bindings_are_known(self, family_id: str, run_ids: tuple[str, ...]) -> bool:
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            for offset in range(0, len(run_ids), 128):
                selected = run_ids[offset:offset + 128]
                placeholders = ",".join("?" for _ in selected)
                count = connection.execute(f"""SELECT count(*) FROM bindings
                    WHERE beichen_run_id IN ({placeholders}) AND family_id=? AND authority_known=1""",
                    (*selected, family_id)).fetchone()[0]
                if count != len(selected):
                    return False
        return True

    def _retire_family(self, connection: sqlite3.Connection, family: Mapping[str, Any]) -> None:
        family_id = family["family_id"]
        receipt = json.loads(family["completion_json"])
        compact_receipt = {key: receipt[key] for key in ("receipt_id", "result_sha256", "outcome_id")}
        connection.execute("DELETE FROM usages WHERE binding_id IN (SELECT binding_id FROM bindings WHERE family_id=?)", (family_id,))
        connection.execute("DELETE FROM finalized_outcomes WHERE beichen_run_id IN (SELECT beichen_run_id FROM bindings WHERE family_id=?)", (family_id,))
        # Closed identities and original registration digests fence late replay;
        # the full disposable metadata is no longer a recovery index.
        connection.execute("UPDATE bindings SET binding_json='{}',trusted_json='{}',continuation_source=NULL,authority_known=0 WHERE family_id=?", (family_id,))
        connection.execute("UPDATE families SET state='retired',completion_json=?,epoch=epoch+1 WHERE family_id=?", (_json(compact_receipt), family_id))
        connection.execute("DELETE FROM family_probes WHERE family_id=?", (family_id,))

    def collect(self, recovery_probe: Callable[[tuple[dict[str, Any], ...]], ArtifactRecoveryProtection],
                *, max_families: int = 8, max_files: int = 32, max_bytes: int = 32 * 1024 * 1024) -> dict[str, int]:
        owner = self._require_open()
        retired = protected = unknown = deferred = 0
        with owner.lock, owner.transaction() as connection:
            candidates = connection.execute("SELECT * FROM families WHERE state='closing' ORDER BY probe_order,family_id LIMIT ?", (max(0, min(max_families, 32)),)).fetchall()
            previous_order = connection.execute("SELECT sequence FROM maintenance_cursors WHERE name='family_probe_order'").fetchone()
            order = int(previous_order[0]) if previous_order is not None else 0
            snapshots = []
            for family in candidates:
                order += 1
                connection.execute("UPDATE families SET probe_order=? WHERE family_id=?", (order, family["family_id"]))
                progress = connection.execute("SELECT * FROM family_probes WHERE family_id=?", (family["family_id"],)).fetchone()
                cursor = progress["binding_cursor"] if progress is not None and progress["epoch"] == family["epoch"] else ""
                bindings = connection.execute("SELECT * FROM bindings WHERE family_id=? AND binding_id>? ORDER BY binding_id LIMIT 129", (family["family_id"], cursor)).fetchall()
                has_more = len(bindings) > 128
                bindings = bindings[:128]
                for row in bindings:
                    if row["registration_sha256"] != _digest([row["binding_json"], row["trusted_json"]]):
                        owner.fail("xingshi.formal.artifact_catalog_unavailable")
                        raise FormalArtifactLifecycleError(owner.failure)
                snapshots.append((dict(family), has_more, tuple({"binding": json.loads(row["binding_json"]),
                    "trusted_metadata": json.loads(row["trusted_json"]), "binding_id": row["binding_id"],
                    "family_id": row["family_id"], "authority_known": bool(row["authority_known"])} for row in bindings)))
            connection.execute("""INSERT INTO maintenance_cursors VALUES ('family_probe_order',?)
                ON CONFLICT(name) DO UPDATE SET sequence=excluded.sequence""", (order,))
        for family, has_more, bindings in snapshots:
            if not family["authority_known"] or any(not item["authority_known"] for item in bindings):
                protection = ArtifactRecoveryProtection(True, True, ("authority_unknown",))
            elif not bindings:
                # A host-only/no-tools completion owns no disposable material.
                protection = ArtifactRecoveryProtection(False)
            else:
                try:
                    protection = recovery_probe(bindings)
                    if not isinstance(protection, ArtifactRecoveryProtection):
                        raise ValueError("invalid recovery projection")
                except Exception:
                    protection = ArtifactRecoveryProtection(True, True, ("recovery_probe_failed",))
            if protection.protected or protection.unknown:
                protected += 1
                unknown += int(protection.unknown)
                with owner.lock:
                    owner.diagnostics.extend(protection.reasons[:4])
                    with owner.transaction() as connection:
                        connection.execute("DELETE FROM family_probes WHERE family_id=?", (family["family_id"],))
                continue
            with owner.lock, owner.transaction() as connection:
                current = connection.execute("SELECT state,epoch FROM families WHERE family_id=?", (family["family_id"],)).fetchone()
                if (current is None or current["state"] != "closing" or current["epoch"] != family["epoch"]
                        or family["family_id"] in owner.pin_families.values()
                        or connection.execute("""SELECT 1 FROM publications JOIN bindings USING(binding_id)
                            WHERE family_id=? LIMIT 1""", (family["family_id"],)).fetchone() is not None):
                    protected += 1
                    continue
                if has_more:
                    connection.execute("""INSERT INTO family_probes VALUES (?,?,?)
                        ON CONFLICT(family_id) DO UPDATE SET epoch=excluded.epoch,binding_cursor=excluded.binding_cursor""",
                        (family["family_id"], family["epoch"], bindings[-1]["binding_id"]))
                    deferred += 1
                else:
                    self._retire_family(connection, family)
                    retired += 1
        deleted = self._sweep_unused(max_files=max_files, max_bytes=max_bytes)
        return {"retired_families": retired, "protected_families": protected, "unknown_families": unknown,
                "deferred_families": deferred, "deleted_files": deleted}

    def _schedule_delete(self, connection: sqlite3.Connection, artifact: sqlite3.Row, *, eviction: bool) -> bool:
        key = artifact["artifact_key"]
        if (key in self._owner.writers or any(artifact_key == key for _, artifact_key in self._owner.pins)
                or connection.execute("SELECT 1 FROM publications WHERE artifact_key=?", (key,)).fetchone()
                or connection.execute("SELECT 1 FROM publication_dependencies WHERE dependency_key=?", (key,)).fetchone()
                or connection.execute("SELECT 1 FROM dependencies WHERE dependency_key=? LIMIT 1", (key,)).fetchone()):
            return False
        if not eviction and connection.execute("SELECT 1 FROM usages WHERE artifact_key=? LIMIT 1", (key,)).fetchone():
            return False
        paths = self._paths(key, artifact["kind"], json.loads(artifact["paths_json"]))
        trash = f"lifecycle_trash/{uuid.uuid4().hex}.trash"
        connection.execute("UPDATE artifacts SET state='delete_pending',eviction=? WHERE artifact_key=?", (int(eviction), key))
        connection.execute("INSERT INTO deletions(artifact_key,source_path,trash_path) VALUES (?,?,?)", (key, paths[0], trash))
        return True

    def _sweep_unused(self, *, max_files: int, max_bytes: int) -> int:
        owner = self._require_open()
        budget_files = max(0, min(max_files, 128))
        with owner.lock, owner.transaction() as connection:
            existing = int(connection.execute("SELECT count(*) FROM deletions").fetchone()[0])
            candidates = connection.execute("""SELECT artifacts.* FROM artifacts
                WHERE ((state IN ('ready','orphan')
                    AND NOT EXISTS (SELECT 1 FROM usages WHERE usages.artifact_key=artifacts.artifact_key))
                    OR (state='staging_recovery' AND rebuildable=1))
                  AND NOT EXISTS (SELECT 1 FROM dependencies WHERE dependencies.dependency_key=artifacts.artifact_key)
                ORDER BY artifact_key LIMIT ?""", (max(0, budget_files - existing),)).fetchall()
            for artifact in candidates:
                self._schedule_delete(connection, artifact, eviction=artifact["state"] == "staging_recovery")
        return self.resume_deletions(max_files=budget_files, max_bytes=max_bytes)

    def evict_derived(self, *, max_files: int = 8, max_bytes: int = 32 * 1024 * 1024,
                      exclude: Sequence[str] = ()) -> int:
        owner = self._require_open()
        with owner.lock, owner.transaction() as connection:
            candidates = connection.execute("SELECT * FROM artifacts WHERE rebuildable=1 AND state='ready' ORDER BY artifact_key LIMIT ?", (max(0, min(max_files, 32)) + len(exclude),)).fetchall()
            planned = 0
            for artifact in candidates:
                if artifact["artifact_key"] not in exclude and planned < max_files:
                    planned += int(self._schedule_delete(connection, artifact, eviction=True))
        return self.resume_deletions(max_files=max_files, max_bytes=max_bytes)

    def resume_deletions(self, *, max_files: int = 32, max_bytes: int = 32 * 1024 * 1024) -> int:
        with self._owner.io_lock:
            work, deleted, released_bytes = self._resume_publication_files(max_files=max_files, max_bytes=max_bytes)
            if work < max_files and released_bytes < max_bytes:
                deleted += self._resume_deletions(max_files=max_files - work, max_bytes=max_bytes - released_bytes)
            return deleted

    def _resume_publication_files(self, *, max_files: int, max_bytes: int) -> tuple[int, int, int]:
        owner = self._require_open()
        work = deleted = released_bytes = 0
        with owner.lock, owner.transaction() as connection:
            snapshots = [dict(row) for row in connection.execute("""SELECT publication_files.*,artifacts.kind,
                artifacts.paths_json FROM publication_files JOIN artifacts USING(artifact_key)
                WHERE publication_files.state!='owned' ORDER BY file_id LIMIT ?""", (max(0, min(max_files, 128)),))]
        for row in snapshots:
            with owner.lock, owner.transaction() as connection:
                current = connection.execute("""SELECT publication_files.*,artifacts.state AS artifact_state
                    FROM publication_files JOIN artifacts USING(artifact_key) WHERE file_id=?""", (row["file_id"],)).fetchone()
                if (current is None or current["state"] == "owned" or row["artifact_key"] in owner.writers
                        or any(artifact_key == row["artifact_key"] for _, artifact_key in owner.pins)
                        or connection.execute("SELECT 1 FROM publications WHERE token=?", (row["publication_token"],)).fetchone()):
                    continue
                paths = self._publication_paths(row["artifact_key"], row["kind"], json.loads(row["paths_json"])[0], row["publication_token"])
                if (paths.get(row["role"]) != row["relative_path"]
                        or not re.fullmatch(r"lifecycle_trash/[0-9a-f]{32}\.trash", row["trash_path"])):
                    owner.fail("xingshi.formal.artifact_catalog_unavailable")
                    raise FormalArtifactLifecycleError(owner.failure)
                source = self.directory / row["relative_path"]
                trash = self.directory / row["trash_path"]
                if trash.resolve().relative_to(self.directory).as_posix() != row["trash_path"] or trash.is_symlink():
                    raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
                if row["role"] == "final_journal" and source.exists() and current["artifact_state"] == "ready":
                    # Never remove a hot rollback journal and then trust the same
                    # final cache. The immutable input can rebuild this index.
                    connection.execute("UPDATE artifacts SET state='staging_recovery' WHERE artifact_key=?", (row["artifact_key"],))
                size = source.stat().st_size if source.exists() else trash.stat().st_size if trash.exists() else 0
                if released_bytes and released_bytes + size > max_bytes:
                    continue
                connection.execute("UPDATE publication_files SET state='delete_pending',byte_count=? WHERE file_id=?", (size, row["file_id"]))
            try:
                work += 1
                existed = source.exists() or trash.exists()
                trash.parent.mkdir(parents=True, exist_ok=True)
                if source.exists():
                    if trash.exists():
                        raise OSError("publication source and recorded trash both exist")
                    os.replace(source, trash)
                    _sync_directory(source.parent)
                    _sync_directory(trash.parent)
                with owner.lock, owner.transaction() as connection:
                    connection.execute("UPDATE publication_files SET state='renamed' WHERE file_id=?", (row["file_id"],))
                trash.unlink(missing_ok=True)
                _sync_directory(trash.parent)
                with owner.lock, owner.transaction() as connection:
                    connection.execute("DELETE FROM publication_files WHERE file_id=?", (row["file_id"],))
                deleted += int(existed)
                released_bytes += size
            except OSError:
                owner.diagnostics.append("xingshi.formal.artifact_staging_delete_retry_required")
        return work, deleted, released_bytes

    def _resume_deletions(self, *, max_files: int, max_bytes: int) -> int:
        owner = self._require_open()
        deleted = used_bytes = 0
        with owner.lock, owner.transaction() as connection:
            rows = [dict(row) for row in connection.execute("""SELECT deletions.*,artifacts.kind,
                artifacts.byte_count,artifacts.eviction,artifacts.paths_json FROM deletions
                JOIN artifacts USING(artifact_key)
                WHERE NOT EXISTS (SELECT 1 FROM publication_files WHERE publication_files.artifact_key=artifacts.artifact_key)
                ORDER BY artifact_key LIMIT ?""", (max(0, min(max_files, 128)),))]
        for row in rows:
            if used_bytes and used_bytes + row["byte_count"] > max_bytes:
                continue
            source = self.directory / row["source_path"]
            self._paths(row["artifact_key"], row["kind"], (source,))
            trash = self.directory / row["trash_path"]
            if not re.fullmatch(r"lifecycle_trash/[0-9a-f]{32}\.trash", row["trash_path"]):
                owner.fail("xingshi.formal.artifact_catalog_unavailable")
                raise FormalArtifactLifecycleError(owner.failure)
            if trash.resolve().relative_to(self.directory).as_posix() != row["trash_path"] or trash.is_symlink():
                raise FormalArtifactLifecycleError("xingshi.formal.artifact_path_invalid")
            try:
                trash.parent.mkdir(parents=True, exist_ok=True)
                if source.exists():
                    if trash.exists():
                        raise OSError("source and recorded trash both exist")
                    os.replace(source, trash)
                    _sync_directory(source.parent)
                    _sync_directory(trash.parent)
                with owner.lock, owner.transaction() as connection:
                    connection.execute("UPDATE deletions SET stage='renamed' WHERE artifact_key=?", (row["artifact_key"],))
                trash.unlink(missing_ok=True)
                _sync_directory(trash.parent)
                with owner.lock, owner.transaction() as connection:
                    connection.execute("DELETE FROM deletions WHERE artifact_key=?", (row["artifact_key"],))
                    if row["eviction"]:
                        connection.execute("UPDATE artifacts SET state='evicted',byte_count=0,eviction=0 WHERE artifact_key=?", (row["artifact_key"],))
                    else:
                        connection.execute("DELETE FROM dependencies WHERE artifact_key=?", (row["artifact_key"],))
                        connection.execute("DELETE FROM artifacts WHERE artifact_key=?", (row["artifact_key"],))
                used_bytes += row["byte_count"]
                deleted += 1
            except OSError:
                owner.diagnostics.append("xingshi.formal.artifact_delete_retry_required")
        return deleted
