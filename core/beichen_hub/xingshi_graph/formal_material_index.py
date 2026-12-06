from __future__ import annotations

import hashlib
import json
import os
import re
import sqlite3
from contextlib import AbstractContextManager, closing
from pathlib import Path
from typing import Any, Callable, Iterable, Mapping
from uuid import uuid4

from .sqlite_database import sqlite_file_uri


INDEX_VERSION = 2
_TABLE_IDENTIFIERS = {
    "events": "event_id",
    "organizations": "organization_id",
    "cognitions": "cognition_id",
    "temporary_knowledge": "knowledge_id",
    "relationships": "subject_alias",
}
_LARGE_HEADER_KEYS = {
    "selected_evidence_batches", "allowed_source_refs", "available_evidence_refs",
    "formal_table_views", "formal_table_bindings", "relationship_subject_bindings",
    "reflection_evidence_bundle", "reflection_prompt_state", "reflection_task_context",
}


def reflection_context_from_state(state: Mapping[str, Any]) -> Mapping[str, Any] | None:
    for key in ("reflection_context", "reflection_task_context", "reflection"):
        value = state.get(key)
        if isinstance(value, Mapping):
            return value
    return None


def reflection_pages_from_state(state: Mapping[str, Any]) -> list[Any]:
    context = reflection_context_from_state(state) or {}
    candidates: list[Any] = []
    for key in ("evidence_pages", "pages", "read_pages"):
        value = context.get(key)
        if isinstance(value, list):
            candidates = value
            break
    if not candidates:
        for key in ("reflection_evidence_pages", "reflection_pages"):
            value = state.get(key)
            if isinstance(value, list):
                candidates = value
                break
    evidence = context.get("evidence")
    if not candidates and isinstance(evidence, Mapping):
        for key in ("pages", "batches", "records"):
            value = evidence.get(key)
            if isinstance(value, list):
                candidates = value
                break
    return candidates


def reflection_context_without_pages(context: Mapping[str, Any]) -> dict[str, Any]:
    result = {key: value for key, value in context.items() if key not in {"evidence_pages", "pages", "read_pages"}}
    evidence = result.get("evidence")
    if isinstance(evidence, Mapping):
        result["evidence"] = {key: value for key, value in evidence.items() if key not in {"pages", "batches", "records"}}
    return result


def compact_reflection_context(context: Mapping[str, Any] | None, *, indexed: bool = False) -> dict[str, Any] | None:
    if context is None:
        return None
    if not isinstance(context, Mapping):
        raise ValueError("xingshi.formal.reflection_context_invalid")
    result = reflection_context_without_pages(context)
    for container in (result, result.get("preview")):
        if not isinstance(container, Mapping):
            continue
        if container is not result:
            container = dict(container)
            result["preview"] = container
        target = container.get("target")
        if isinstance(target, Mapping):
            container["target"] = {key: value for key, value in target.items() if key != "content"}
    if indexed:
        result["reflection_material_indexed"] = True
    return result


def _json(value: Any) -> str:
    return json.dumps(value, allow_nan=False, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _digest(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


class FormalMaterialIndex:
    """Derived, explicit resolvers for an immutable, verified reading view."""

    def __init__(
        self, path: Path, view_sha256: str,
        pin: Callable[[], AbstractContextManager[Any]],
        *, repair: Callable[[], None] | None = None,
        publish_growth: Callable[[int], AbstractContextManager[Any]] | None = None,
    ) -> None:
        self.path = path
        self.view_sha256 = view_sha256
        self._pin = pin
        self._repair = repair
        self._repaired = False
        self._publish_growth = publish_growth

    @staticmethod
    def validate(path: Path, view_sha256: str) -> None:
        with closing(sqlite3.connect(f"{sqlite_file_uri(path)}?mode=ro", uri=True)) as connection:
            row = connection.execute(
                "SELECT version, view_sha256, ready FROM identity WHERE singleton=1"
            ).fetchone()
            if row != (INDEX_VERSION, view_sha256, 1):
                raise ValueError("xingshi.formal.reading_index_invalid")

    @classmethod
    def build(
        cls, path: Path, view: dict[str, Any], projected: dict[str, Any],
        ref_to_alias: Mapping[str, str], *, staging_path: Path | None = None,
    ) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        temporary = staging_path if staging_path is not None else path.with_name(f".{path.name}.{uuid4().hex}.tmp")
        if (temporary.parent.resolve() != path.parent.resolve()
                or not re.fullmatch(rf"\.{re.escape(path.name)}\.[0-9a-f]{{32}}\.tmp", temporary.name)):
            raise ValueError("xingshi.formal.artifact_staging_path_invalid")
        created = False
        try:
            # Own the stage before SQLite may create its rollback journal.
            with temporary.open("xb"):
                created = True
            with closing(sqlite3.connect(temporary)) as db, db:
                db.executescript("""
                    PRAGMA journal_mode=DELETE;
                    PRAGMA synchronous=FULL;
                    CREATE TABLE identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                        version INTEGER NOT NULL, view_sha256 TEXT NOT NULL, ready INTEGER NOT NULL);
                    CREATE TABLE headers(key TEXT PRIMARY KEY, payload TEXT NOT NULL, sha256 TEXT NOT NULL);
                    CREATE TABLE aliases(alias TEXT PRIMARY KEY, source_ref TEXT UNIQUE NOT NULL);
                    CREATE TABLE pages(kind TEXT NOT NULL, ordinal INTEGER NOT NULL,
                        payload TEXT NOT NULL, sha256 TEXT NOT NULL, PRIMARY KEY(kind, ordinal));
                    CREATE TABLE raw_records(record_ordinal INTEGER PRIMARY KEY, payload TEXT NOT NULL,
                        sha256 TEXT NOT NULL);
                    CREATE TABLE source_records(source_ref TEXT NOT NULL, ordinal INTEGER NOT NULL,
                        record_ordinal INTEGER NOT NULL REFERENCES raw_records(record_ordinal),
                        PRIMARY KEY(source_ref, ordinal));
                    CREATE TABLE exact_pages(alias TEXT NOT NULL, page_bytes INTEGER NOT NULL,
                        ordinal INTEGER NOT NULL, payload TEXT NOT NULL, sha256 TEXT NOT NULL,
                        PRIMARY KEY(alias, page_bytes, ordinal));
                    CREATE TABLE exact_metadata(alias TEXT NOT NULL, page_bytes INTEGER NOT NULL,
                        page_count INTEGER NOT NULL, total_bytes INTEGER NOT NULL,
                        PRIMARY KEY(alias, page_bytes));
                    CREATE TABLE table_metadata(collection TEXT PRIMARY KEY, row_count INTEGER NOT NULL);
                    CREATE TABLE table_rows(collection TEXT NOT NULL, ordinal INTEGER NOT NULL,
                        identifier TEXT, revision INTEGER, payload TEXT NOT NULL, sha256 TEXT NOT NULL,
                        PRIMARY KEY(collection, ordinal));
                    CREATE INDEX table_identifier ON table_rows(collection, identifier);
                    CREATE TABLE subjects(alias TEXT PRIMARY KEY, candidate_id TEXT NOT NULL,
                        person_id TEXT, payload TEXT NOT NULL, sha256 TEXT NOT NULL);
                    CREATE INDEX subject_candidate ON subjects(candidate_id);
                    CREATE INDEX subject_person ON subjects(person_id);
                    CREATE TABLE channel_aliases(alias TEXT PRIMARY KEY, payload TEXT NOT NULL,
                        sha256 TEXT NOT NULL);
                    CREATE TABLE relationship_targets(kind TEXT NOT NULL, target_key TEXT NOT NULL,
                        target_value TEXT NOT NULL, PRIMARY KEY(kind, target_key, target_value));
                    CREATE TABLE membership_identities(identity_key TEXT NOT NULL, identity_value TEXT NOT NULL,
                        PRIMARY KEY(identity_key, identity_value));
                """)
                db.execute("INSERT INTO identity VALUES(1, ?, ?, 0)", (INDEX_VERSION, view["view_sha256"]))
                for key, value in view.items():
                    if key not in _LARGE_HEADER_KEYS:
                        text = _json(value)
                        db.execute("INSERT INTO headers VALUES(?, ?, ?)", (key, text, _digest(text)))
                reflection = view.get("reflection_task_context")
                if isinstance(reflection, dict):
                    text = _json(reflection_context_without_pages(reflection))
                    db.execute("INSERT INTO headers VALUES('reflection_task_context', ?, ?)", (text, _digest(text)))
                prompt_state = view.get("reflection_prompt_state")
                if isinstance(prompt_state, dict):
                    text = _json(prompt_state)
                    db.execute("INSERT INTO headers VALUES('reflection_prompt_state', ?, ?)", (text, _digest(text)))
                evidence = view.get("reflection_evidence_bundle")
                reflection_pages = evidence.get("p0_batches") if isinstance(evidence, dict) else None
                reflection_evidence_indexed = isinstance(reflection_pages, list)
                if not isinstance(reflection_pages, list):
                    reflection_pages = reflection_pages_from_state({"reflection_context": reflection})
                for ordinal, page in enumerate(reflection_pages):
                    text = _json(page)
                    db.execute("INSERT INTO pages VALUES('reflection', ?, ?, ?)", (ordinal, text, _digest(text)))
                db.executemany("INSERT INTO aliases VALUES(?, ?)", ((alias, ref) for ref, alias in ref_to_alias.items()))
                for kind, batches in (
                    ("raw", view.get("selected_evidence_batches") or []),
                    ("projected", projected.get("selected_evidence_batches") or []),
                ):
                    for ordinal, batch in enumerate(batches):
                        text = _json(batch)
                        db.execute("INSERT INTO pages VALUES(?, ?, ?, ?)", (kind, ordinal, text, _digest(text)))
                source_ordinals: dict[str, int] = {}
                record_ordinal = 0
                for batch in view.get("selected_evidence_batches") or []:
                    for record in batch.get("records") or []:
                        text = _json(record)
                        db.execute("INSERT INTO raw_records VALUES(?, ?, ?)", (record_ordinal, text, _digest(text)))
                        for source_ref in dict.fromkeys(record.get("allowed_source_refs") or []):
                            ordinal = source_ordinals.get(source_ref, 0)
                            db.execute("INSERT INTO source_records VALUES(?, ?, ?)", (source_ref, ordinal, record_ordinal))
                            source_ordinals[source_ref] = ordinal + 1
                        record_ordinal += 1
                bindings = view.get("formal_table_bindings") or {}
                tables = view.get("formal_table_views") or {}
                for collection, rows in tables.items():
                    if not isinstance(rows, list):
                        raise ValueError("xingshi.formal.table_rows_invalid")
                    db.execute("INSERT INTO table_metadata VALUES(?, ?)", (collection, len(rows)))
                    id_field = _TABLE_IDENTIFIERS.get(collection)
                    for ordinal, row in enumerate(rows):
                        identifier = row.get(id_field) if id_field else None
                        revision = (bindings.get(collection) or {}).get(identifier, row.get("revision"))
                        text = _json({**row, "revision": revision} if isinstance(revision, int) else row)
                        db.execute("INSERT INTO table_rows VALUES(?, ?, ?, ?, ?, ?)",
                                   (collection, ordinal, identifier, revision, text, _digest(text)))
                subject_bindings = view.get("relationship_subject_bindings") or {}
                subject_aliases: set[str] = set()
                for visible in tables.get("relationships") or []:
                    alias = visible.get("subject_alias")
                    binding = subject_bindings.get(alias)
                    if not isinstance(alias, str) or not isinstance(binding, dict) or alias in subject_aliases:
                        raise ValueError("xingshi.formal.relationship_subjects_invalid")
                    subject_aliases.add(alias)
                    subject = {
                        **binding, "relationship_writable": bool(visible.get("can_stage_relationship")),
                        "names": visible.get("names") or [], "visible": visible,
                    }
                    text = _json(subject)
                    db.execute("INSERT INTO subjects VALUES(?, ?, ?, ?, ?)",
                               (alias, binding["candidate_id"], binding.get("person_id"), text, _digest(text)))
                    for channel_alias, channel in (binding.get("channel_identity_aliases") or {}).items():
                        text = _json(channel)
                        db.execute("INSERT INTO channel_aliases VALUES(?, ?, ?)", (channel_alias, text, _digest(text)))
                    person_id = binding.get("person_id")
                    if person_id:
                        db.execute("INSERT OR IGNORE INTO relationship_targets VALUES('person', ?, '')", (person_id,))
                    for key, value in (binding.get("channel_identity_index") or {}).items():
                        db.execute("INSERT OR IGNORE INTO relationship_targets VALUES('channel', ?, ?)", (key, value))
                    current = binding.get("current_channel_identity_index") or {}
                    if current:
                        key, value = sorted(current.items())[0]
                        db.execute("INSERT OR IGNORE INTO membership_identities VALUES(?, ?)", (key, value))
                if subject_aliases != set(subject_bindings):
                    raise ValueError("xingshi.formal.relationship_subjects_invalid")
                summaries = {
                    "raw_page_count": len(view.get("selected_evidence_batches") or []),
                    "projected_page_count": len(projected.get("selected_evidence_batches") or []),
                    "record_fragments": sum(len(batch.get("records") or []) for batch in projected.get("selected_evidence_batches") or []),
                    "reflection_page_count": len(reflection_pages),
                    "reflection_context_indexed": isinstance(reflection, dict),
                    "reflection_evidence_indexed": reflection_evidence_indexed,
                }
                for key, value in summaries.items():
                    text = _json(value)
                    db.execute("INSERT INTO headers VALUES(?, ?, ?)", (key, text, _digest(text)))
                db.execute("UPDATE identity SET ready=1 WHERE singleton=1")
            # Windows fsync requires write access; r+b preserves the SQLite bytes.
            with temporary.open("r+b") as stream:
                os.fsync(stream.fileno())
            os.replace(temporary, path)
        finally:
            if created:
                temporary.unlink(missing_ok=True)

    def _query(self, statement: str, parameters: tuple[Any, ...]) -> list[tuple[Any, ...]]:
        try:
            with self._pin(), closing(sqlite3.connect(f"{sqlite_file_uri(self.path)}?mode=ro", uri=True)) as db:
                cursor = db.execute(statement, parameters)
                rows = cursor.fetchall()
                columns = [item[0] for item in cursor.description]
                if columns[-2:] == ["payload", "sha256"]:
                    for row in rows:
                        self._payload(row)
                return rows
        except (sqlite3.Error, ValueError) as error:
            if self._repair is None or self._repaired or (isinstance(error, ValueError) and str(error) not in {"xingshi.formal.reading_index_invalid", "xingshi.formal.artifact_evicted"}):
                raise
            self._repaired = True
            self._repair()
            return self._query(statement, parameters)

    @staticmethod
    def _payload(row: tuple[Any, ...]) -> Any:
        text, sha256 = row[-2:]
        if _digest(text) != sha256:
            raise ValueError("xingshi.formal.reading_index_invalid")
        try:
            return json.loads(text)
        except (TypeError, ValueError) as error:
            raise ValueError("xingshi.formal.reading_index_invalid") from error

    def header(self, key: str, default: Any = None) -> Any:
        rows = self._query("SELECT payload, sha256 FROM headers WHERE key=?", (key,))
        return self._payload(rows[0]) if rows else default

    def reflection_context(self, run_id: str) -> dict[str, Any] | None:
        context = self.header(f"reflection_legacy_context:{run_id}")
        return context if context is not None else self.header("reflection_task_context")

    def has_reflection_context(self, run_id: str) -> bool:
        return bool(self._query("SELECT 1 FROM headers WHERE key IN (?, ?) LIMIT 1", ("reflection_task_context", f"reflection_legacy_context:{run_id}")))

    def has_reflection_materials(self, run_id: str) -> bool:
        if self.header("reflection_context_indexed", False) and self.header("reflection_evidence_indexed", False):
            return True
        return self.header(f"reflection_legacy_page_count:{run_id}") is not None

    def reflection_page_count(self, run_id: str) -> int:
        legacy_count = self.header(f"reflection_legacy_page_count:{run_id}")
        return int(legacy_count) if legacy_count is not None else self.page_count("reflection")

    def reflection_page(self, run_id: str, ordinal: int) -> dict[str, Any]:
        kind = f"reflection_legacy:{run_id}" if self.header(f"reflection_legacy_page_count:{run_id}") is not None else "reflection"
        return self.page(kind, ordinal)

    def save_legacy_reflection(self, run_id: str, state: Mapping[str, Any]) -> None:
        if self.has_reflection_materials(run_id):
            return
        context = reflection_context_from_state(state)
        if context is None:
            return
        pages = reflection_pages_from_state(state)
        context_text = _json(reflection_context_without_pages(context))
        serialized = [_json(page) for page in pages]
        reservation = self.path.stat().st_size + len(context_text.encode("utf-8")) * 2 + sum(len(text.encode("utf-8")) * 2 + 4096 for text in serialized) + 64 * 1024
        publication = self._publish_growth(reservation) if self._publish_growth is not None else self._pin()
        with publication, self._pin(), closing(sqlite3.connect(self.path)) as db, db:
            key = f"reflection_legacy_context:{run_id}"
            if db.execute("SELECT 1 FROM headers WHERE key=?", (key,)).fetchone():
                return
            db.execute("INSERT INTO headers VALUES(?, ?, ?)", (key, context_text, _digest(context_text)))
            count_text = _json(len(serialized))
            db.execute("INSERT INTO headers VALUES(?, ?, ?)", (f"reflection_legacy_page_count:{run_id}", count_text, _digest(count_text)))
            for ordinal, text in enumerate(serialized):
                db.execute("INSERT INTO pages VALUES(?, ?, ?, ?)", (f"reflection_legacy:{run_id}", ordinal, text, _digest(text)))

    def source_ref(self, alias: str) -> str | None:
        rows = self._query("SELECT source_ref FROM aliases WHERE alias=?", (alias,))
        return rows[0][0] if rows else None

    def source_alias(self, source_ref: str) -> str | None:
        rows = self._query("SELECT alias FROM aliases WHERE source_ref=?", (source_ref,))
        return rows[0][0] if rows else None

    def page_count(self, kind: str) -> int:
        return int(self.header(f"{kind}_page_count", 0))

    def page(self, kind: str, ordinal: int) -> dict[str, Any]:
        rows = self._query("SELECT payload, sha256 FROM pages WHERE kind=? AND ordinal=?", (kind, ordinal))
        if not rows:
            raise ValueError("xingshi.formal.source_page_invalid")
        return self._payload(rows[0])

    def source_records(self, source_ref: str) -> list[dict[str, Any]]:
        return [self._payload(row) for row in self._query(
            "SELECT raw_records.payload, raw_records.sha256 FROM source_records JOIN raw_records USING(record_ordinal) WHERE source_ref=? ORDER BY ordinal", (source_ref,))]

    def exact_metadata(self, alias: str, page_bytes: int) -> dict[str, int] | None:
        rows = self._query("SELECT page_count, total_bytes FROM exact_metadata WHERE alias=? AND page_bytes=?", (alias, page_bytes))
        return {"page_count": rows[0][0], "total_bytes": rows[0][1]} if rows else None

    def save_exact_pages(self, alias: str, page_bytes: int, pages: Iterable[list[dict[str, Any]]]) -> dict[str, int]:
        serialized = [_json(records) for records in pages]
        reservation = self.path.stat().st_size + sum(len(text.encode("utf-8")) * 2 + 4096 for text in serialized) + 64 * 1024
        publication = self._publish_growth(reservation) if self._publish_growth is not None else self._pin()
        with publication, self._pin(), closing(sqlite3.connect(self.path)) as db, db:
            existing = db.execute("SELECT page_count, total_bytes FROM exact_metadata WHERE alias=? AND page_bytes=?", (alias, page_bytes)).fetchone()
            if existing:
                return {"page_count": existing[0], "total_bytes": existing[1]}
            count = total_bytes = 0
            for ordinal, text in enumerate(serialized):
                db.execute("INSERT INTO exact_pages VALUES(?, ?, ?, ?, ?)", (alias, page_bytes, ordinal, text, _digest(text)))
                count += 1
                total_bytes += len(text.encode("utf-8"))
            db.execute("INSERT INTO exact_metadata VALUES(?, ?, ?, ?)", (alias, page_bytes, count, total_bytes))
        return {"page_count": count, "total_bytes": total_bytes}

    def exact_page(self, alias: str, page_bytes: int, ordinal: int) -> list[dict[str, Any]]:
        rows = self._query("SELECT payload, sha256 FROM exact_pages WHERE alias=? AND page_bytes=? AND ordinal=?", (alias, page_bytes, ordinal))
        return self._payload(rows[0]) if rows else []

    def row_count(self, collection: str) -> int:
        rows = self._query("SELECT row_count FROM table_metadata WHERE collection=?", (collection,))
        return rows[0][0] if rows else 0

    def has_table(self, collection: str) -> bool:
        return bool(self._query("SELECT 1 FROM table_metadata WHERE collection=?", (collection,)))

    def row_page(self, collection: str, offset: int, limit: int) -> list[dict[str, Any]]:
        rows = [self._payload(row) for row in self._query(
            "SELECT payload, sha256 FROM table_rows WHERE collection=? AND ordinal>=? AND ordinal<? ORDER BY ordinal",
            (collection, offset, offset + limit))]
        for row in rows:
            row.pop("revision", None)
        return rows

    def row(self, collection: str, identifier: str) -> dict[str, Any] | None:
        rows = self._query("SELECT payload, sha256 FROM table_rows WHERE collection=? AND identifier=? LIMIT 2", (collection, identifier))
        if len(rows) > 1:
            raise ValueError("xingshi.formal.table_selector_ambiguous")
        if not rows:
            return None
        return self._payload(rows[0])

    def subject(self, alias: str) -> dict[str, Any] | None:
        rows = self._query("SELECT payload, sha256 FROM subjects WHERE alias=?", (alias,))
        return self._payload(rows[0]) if rows else None

    def next_subject_ordinal(self) -> int:
        rows = self._query("SELECT alias FROM subjects ORDER BY alias DESC LIMIT 1", ())
        return int(rows[0][0][1:]) + 1 if rows else 1

    def has_candidate(self, candidate_id: str) -> bool:
        return bool(self._query("SELECT 1 FROM subjects WHERE candidate_id=? LIMIT 1", (candidate_id,)))

    def channel_alias(self, alias: str) -> dict[str, Any] | None:
        rows = self._query("SELECT payload, sha256 FROM channel_aliases WHERE alias=?", (alias,))
        return self._payload(rows[0]) if rows else None

    def has_relationship_target(self, target: tuple[str, ...]) -> bool:
        return bool(self._query("SELECT 1 FROM relationship_targets WHERE kind=? AND target_key=? AND target_value=?", (target[0], target[1], target[2] if len(target) == 3 else "")))

    def has_membership_identity(self, key: str, value: str) -> bool:
        return bool(self._query("SELECT 1 FROM membership_identities WHERE identity_key=? AND identity_value=?", (key, value)))
