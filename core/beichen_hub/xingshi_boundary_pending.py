from __future__ import annotations

import hashlib
import json
import sqlite3
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Sequence

from .contracts import ContextFragment
from .xingshi_notice_policy import TASK_BOUNDARY_KINDS, XingshiNotice


TASK_BOUNDARY_PROVIDER = "xingshi.task_boundary.pending"
DESKTOP_HISTORY_WORKSPACE = "yichen.desktop.history.v1"
_MAX_PENDING = 256
_MAX_IDENTITIES = 65_536
_MAX_SELECTED = 8


class TaskBoundaryPendingError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


class TaskBoundaryPendingRepository:
    """Delivery and model-consumption receipts, separate from formal memory."""

    def __init__(self, data_root: Path) -> None:
        directory = data_root / "runtime_state" / "beichen_hub"
        directory.mkdir(parents=True, exist_ok=True)
        self.path = directory / "xingshi_boundary_pending.sqlite3"
        try:
            with self._connect() as connection:
                connection.executescript("""
                    PRAGMA journal_mode=WAL;
                    PRAGMA synchronous=FULL;
                    PRAGMA max_page_count=8192;
                    CREATE TABLE IF NOT EXISTS task_boundary_pending (
                        sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                        notice_id TEXT NOT NULL UNIQUE,
                        owner_id TEXT NOT NULL,
                        workspace_id TEXT NOT NULL,
                        formal_run_id TEXT NOT NULL,
                        generation INTEGER NOT NULL,
                        phase TEXT NOT NULL CHECK(phase IN ('start', 'end')),
                        phase_version INTEGER NOT NULL CHECK(phase_version=1),
                        outcome_id TEXT NOT NULL,
                        envelope_sha256 TEXT NOT NULL,
                        text_sha256 TEXT NOT NULL,
                        text TEXT,
                        history_ready INTEGER NOT NULL DEFAULT 0 CHECK(history_ready IN (0, 1)),
                        consumed_invocation_id TEXT,
                        completion_database_workspace_id TEXT,
                        completion_state TEXT,
                        completion_commit_observation TEXT,
                        completion_receipt_id TEXT,
                        completion_result_sha256 TEXT,
                        completion_evidence_sha256 TEXT,
                        completion_candidate_sequence INTEGER,
                        CHECK((text IS NULL) = (consumed_invocation_id IS NOT NULL)),
                        UNIQUE(owner_id, workspace_id, formal_run_id, generation, phase, phase_version, outcome_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_task_boundary_pending_scope
                    ON task_boundary_pending(owner_id, workspace_id, history_ready, sequence);
                """)
                columns = {row[1] for row in connection.execute("PRAGMA table_info(task_boundary_pending)")}
                for column in (
                    "completion_database_workspace_id", "completion_state", "completion_commit_observation",
                    "completion_receipt_id", "completion_result_sha256", "completion_evidence_sha256",
                ):
                    if column not in columns:
                        connection.execute(f"ALTER TABLE task_boundary_pending ADD COLUMN {column} TEXT")
                if "completion_candidate_sequence" not in columns:
                    connection.execute("ALTER TABLE task_boundary_pending ADD COLUMN completion_candidate_sequence INTEGER")
                connection.execute("""CREATE TABLE IF NOT EXISTS task_boundary_completion_clock (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1), sequence INTEGER NOT NULL)""")
                connection.execute("INSERT OR IGNORE INTO task_boundary_completion_clock VALUES (1,0)")
                connection.execute("""CREATE INDEX IF NOT EXISTS idx_task_boundary_completion_candidates
                    ON task_boundary_pending(history_ready, completion_candidate_sequence)
                    WHERE completion_evidence_sha256 IS NOT NULL""")
                connection.execute("""CREATE INDEX IF NOT EXISTS idx_task_boundary_unsequenced_completion
                    ON task_boundary_pending(sequence) WHERE history_ready=1
                    AND completion_evidence_sha256 IS NOT NULL AND completion_candidate_sequence IS NULL""")
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_unavailable") from error

    @contextmanager
    def _connect(self) -> Iterator[sqlite3.Connection]:
        connection = sqlite3.connect(self.path, timeout=0.2)
        try:
            connection.row_factory = sqlite3.Row
            connection.execute("PRAGMA synchronous=FULL")
            with connection:
                yield connection
        finally:
            connection.close()

    @staticmethod
    def _envelope_hash(notice: XingshiNotice) -> str:
        encoded = json.dumps(notice.model_dump(mode="json"), ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        return hashlib.sha256(encoded.encode("utf-8")).hexdigest()

    def existing_delivery_render(self, notice: XingshiNotice) -> tuple[str | None, str] | None:
        """Recover the first admitted rendering even after task-rule upgrades."""
        try:
            with self._connect() as connection:
                row = connection.execute(
                    "SELECT envelope_sha256, text, text_sha256 FROM task_boundary_pending WHERE notice_id=?",
                    (notice.notice_id,),
                ).fetchone()
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_read_failed") from error
        if row is None:
            return None
        if row["envelope_sha256"] != self._envelope_hash(notice):
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_identity_conflict")
        text, text_hash = row["text"], row["text_sha256"]
        if text is not None and hashlib.sha256(text.encode("utf-8")).hexdigest() != text_hash:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_corrupt")
        return text, text_hash

    @staticmethod
    def _completion_evidence(notice: XingshiNotice) -> dict | None:
        data = notice.data
        if (notice.kind != "task_boundary_end" or data.get("state") not in {"completed", "completed_noop"}
                or data.get("commit_observation") != "completion_receipt"
                or data.get("task_outcome") is not None):
            return None
        return {"kind": "task_boundary_end", "owner_id": notice.actor_id,
                "database_workspace_id": data["database_workspace_id"],
                "formal_run_id": data["formal_run_id"], "generation": data["generation"],
                "outcome_id": data["outcome_id"], "state": data["state"],
                "commit_observation": data["commit_observation"], "receipt_id": data["receipt_id"],
                "result_sha256": data["result_sha256"]}

    @staticmethod
    def _completion_hash(evidence: dict) -> str:
        return hashlib.sha256(json.dumps(evidence, ensure_ascii=False, sort_keys=True,
            separators=(",", ":"), allow_nan=False).encode("utf-8")).hexdigest()

    def prepare(self, notice: XingshiNotice, text: str, *, trusted_scope_validated: bool = False) -> bool:
        """Persist full rendered text before history and admission; never consume it."""
        if notice.kind not in TASK_BOUNDARY_KINDS or not text or len(text.encode("utf-8")) > 32_768:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_invalid")
        envelope_hash = self._envelope_hash(notice)
        data = notice.data
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                previous = connection.execute(
                    "SELECT envelope_sha256 FROM task_boundary_pending WHERE notice_id=?",
                    (notice.notice_id,),
                ).fetchone()
                if previous is not None:
                    if previous["envelope_sha256"] != envelope_hash:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_identity_conflict")
                    if trusted_scope_validated:
                        self._persist_completion_evidence(connection, notice)
                    return True
                count = connection.execute(
                    "SELECT COUNT(*), COUNT(text) FROM task_boundary_pending"
                ).fetchone()
                if count[0] >= _MAX_IDENTITIES or count[1] >= _MAX_PENDING:
                    raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_full")
                if data["phase"] == "end" and connection.execute(
                    "SELECT 1 FROM task_boundary_pending WHERE owner_id=? AND workspace_id=? "
                    "AND formal_run_id=? AND generation=? AND phase='start'",
                    (notice.actor_id, notice.workspace_id, data["formal_run_id"], data["generation"]),
                ).fetchone() is None:
                    raise TaskBoundaryPendingError("beichen.xingshi.boundary_start_missing")
                connection.execute("""
                    INSERT INTO task_boundary_pending (
                        notice_id, owner_id, workspace_id, formal_run_id, generation,
                        phase, phase_version, outcome_id, envelope_sha256, text_sha256, text
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """, (
                    notice.notice_id, notice.actor_id, notice.workspace_id,
                    data["formal_run_id"], data["generation"], data["phase"], data["phase_version"],
                    data.get("outcome_id") or "start",
                    envelope_hash, hashlib.sha256(text.encode("utf-8")).hexdigest(), text,
                ))
                if trusted_scope_validated:
                    self._persist_completion_evidence(connection, notice)
                return False
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_write_failed") from error

    def _persist_completion_evidence(self, connection: sqlite3.Connection, notice: XingshiNotice) -> None:
        evidence = self._completion_evidence(notice)
        if evidence is None:
            return
        connection.execute("""UPDATE task_boundary_pending SET
            completion_database_workspace_id=?,completion_state=?,completion_commit_observation=?,
            completion_receipt_id=?,completion_result_sha256=?,completion_evidence_sha256=?
            WHERE notice_id=? AND completion_evidence_sha256 IS NULL""", (
            evidence["database_workspace_id"], evidence["state"], evidence["commit_observation"],
            evidence["receipt_id"], evidence["result_sha256"], self._completion_hash(evidence), notice.notice_id))

    def completion_candidates(self, *, after_sequence: int = 0, limit: int = 8,
                              notice_id: str | None = None) -> list[dict]:
        """Read only durable, admitted success evidence; legacy ends remain unknown."""
        sql = """SELECT completion_candidate_sequence AS sequence,notice_id,owner_id,formal_run_id,generation,outcome_id,
            completion_database_workspace_id,completion_state,completion_commit_observation,
            completion_receipt_id,completion_result_sha256,completion_evidence_sha256
            FROM task_boundary_pending WHERE history_ready=1 AND completion_evidence_sha256 IS NOT NULL
            AND completion_candidate_sequence>?"""
        parameters: tuple = (after_sequence,)
        if notice_id is not None:
            sql += " AND notice_id=?"
            parameters += (notice_id,)
        sql += " ORDER BY completion_candidate_sequence LIMIT ?"
        parameters += (max(0, min(limit, 32)),)
        try:
            with self._connect() as connection:
                rows = connection.execute(sql, parameters).fetchall()
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_read_failed") from error
        candidates = []
        for row in rows:
            evidence = {"kind": "task_boundary_end", "owner_id": row["owner_id"],
                "database_workspace_id": row["completion_database_workspace_id"],
                "formal_run_id": row["formal_run_id"], "generation": row["generation"],
                "outcome_id": row["outcome_id"], "state": row["completion_state"],
                "commit_observation": row["completion_commit_observation"],
                "receipt_id": row["completion_receipt_id"], "result_sha256": row["completion_result_sha256"]}
            if (evidence["state"] not in {"completed", "completed_noop"}
                    or evidence["commit_observation"] != "completion_receipt"
                    or self._completion_hash(evidence) != row["completion_evidence_sha256"]):
                raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_corrupt")
            candidates.append({**evidence, "history_ready": True,
                "sequence": row["sequence"], "notice_id": row["notice_id"]})
        return candidates

    @staticmethod
    def _assign_completion_sequence(connection: sqlite3.Connection, notice_id: str) -> None:
        row = connection.execute("""SELECT completion_candidate_sequence FROM task_boundary_pending
            WHERE notice_id=? AND history_ready=1 AND completion_evidence_sha256 IS NOT NULL""", (notice_id,)).fetchone()
        if row is None or row[0] is not None:
            return
        sequence = int(connection.execute("SELECT sequence FROM task_boundary_completion_clock WHERE singleton=1").fetchone()[0]) + 1
        connection.execute("UPDATE task_boundary_completion_clock SET sequence=? WHERE singleton=1", (sequence,))
        connection.execute("UPDATE task_boundary_pending SET completion_candidate_sequence=? WHERE notice_id=?", (sequence, notice_id))

    def index_unsequenced_completions(self, *, limit: int = 8) -> None:
        """Recover a ready legacy replay interrupted before candidate indexing."""
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                rows = connection.execute("""SELECT notice_id FROM task_boundary_pending WHERE history_ready=1
                    AND completion_evidence_sha256 IS NOT NULL AND completion_candidate_sequence IS NULL
                    ORDER BY sequence LIMIT ?""", (max(0, min(limit, 32)),)).fetchall()
                for row in rows:
                    self._assign_completion_sequence(connection, row["notice_id"])
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_write_failed") from error

    def mark_ready(self, notice: XingshiNotice) -> None:
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                if notice.data["phase"] == "end" and connection.execute(
                    "SELECT 1 FROM task_boundary_pending WHERE owner_id=? AND workspace_id=? "
                    "AND formal_run_id=? AND generation=? AND phase='start' AND history_ready=1",
                    (notice.actor_id, notice.workspace_id, notice.data["formal_run_id"], notice.data["generation"]),
                ).fetchone() is None:
                    raise TaskBoundaryPendingError("beichen.xingshi.boundary_start_missing")
                changed = connection.execute(
                    "UPDATE task_boundary_pending SET history_ready=1 "
                    "WHERE notice_id=? AND owner_id=? AND workspace_id=?",
                    (notice.notice_id, notice.actor_id, notice.workspace_id),
                ).rowcount
                if changed != 1:
                    raise TaskBoundaryPendingError("beichen.xingshi.boundary_receipt_invalid")
                self._assign_completion_sequence(connection, notice.notice_id)
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_write_failed") from error

    def pending_fragments(self, owner_id: str, workspace_id: str, *, max_fragments: int, max_characters: int) -> list[ContextFragment]:
        try:
            with self._connect() as connection:
                rows = connection.execute(
                    "SELECT notice_id, formal_run_id, generation, phase, text, text_sha256 "
                    "FROM task_boundary_pending WHERE owner_id=? AND workspace_id=? "
                    "AND history_ready=1 AND text IS NOT NULL ORDER BY sequence LIMIT ?",
                    (owner_id, workspace_id, max(0, min(_MAX_SELECTED, max_fragments))),
                ).fetchall()
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_read_failed") from error
        fragments: list[ContextFragment] = []
        used = 0
        for row in rows:
            text = row["text"]
            if not isinstance(text, str) or hashlib.sha256(text.encode("utf-8")).hexdigest() != row["text_sha256"]:
                raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_corrupt")
            # Retain a chronological prefix; an oversized start must not expose
            # its end first. The skipped text stays durable and unconsumed.
            if used + len(text) > max_characters:
                break
            fragments.append(ContextFragment(
                fragment_id=f"xingshi-boundary:{row['notice_id']}",
                provider_id=TASK_BOUNDARY_PROVIDER,
                category="task_boundary_audit",
                content=text,
                priority=10_000,
                relevance=1.0,
                provenance="host:task-boundary:durable",
                metadata={
                    "notice_id": row["notice_id"], "owner_id": owner_id,
                    "workspace_id": workspace_id, "formal_run_id": row["formal_run_id"],
                    "generation": row["generation"], "phase": row["phase"],
                    "text_sha256": row["text_sha256"], "audit_only": True, "non_formal": True,
                },
            ))
            used += len(text)
        return fragments

    def acknowledge_fragments(self, fragments: Sequence[ContextFragment], invocation_id: str) -> int:
        if not invocation_id or len(invocation_id) > 160:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_receipt_invalid")
        changed = 0
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                for fragment in fragments:
                    if fragment.provider_id != TASK_BOUNDARY_PROVIDER:
                        continue
                    metadata = fragment.metadata
                    if metadata.get("audit_only") is not True or metadata.get("non_formal") is not True:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_receipt_invalid")
                    changed += connection.execute(
                        "UPDATE task_boundary_pending SET text=NULL, consumed_invocation_id=? "
                        "WHERE notice_id=? AND owner_id=? AND workspace_id=? AND text_sha256=? "
                        "AND history_ready=1 AND text IS NOT NULL",
                        (invocation_id, metadata.get("notice_id"), metadata.get("owner_id"),
                         metadata.get("workspace_id"), hashlib.sha256(fragment.content.encode("utf-8")).hexdigest()),
                    ).rowcount
        except sqlite3.Error as error:
            raise TaskBoundaryPendingError("beichen.xingshi.boundary_store_write_failed") from error
        return changed


def task_boundary_history_session(owner_id: str, workspace_id: str) -> str:
    identity = hashlib.sha256(f"{owner_id}\0{workspace_id}".encode("utf-8")).hexdigest()
    return f"xingshi-boundaries:{identity[:32]}"
