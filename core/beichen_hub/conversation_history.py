from __future__ import annotations

import hashlib
import json
import re
import sqlite3
import threading
import time
from contextlib import nullcontext
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from .conversation_citations import (
    MAX_CITATION_RECORD_BYTES, citation_rows, confirmed_native_text,
    native_final_text_block, native_text_sha256,
)


HISTORY_PAGE_SIZE = 30
DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID = "yichen.desktop.history.v1"
_NATIVE_SESSION_ID = re.compile(r"[0-9]{12}(?:-[1-9][0-9]{0,15})?")
_NATIVE_MUTATION_ID = re.compile(r"[0-9a-f]{32}")
_NATIVE_SESSION_IDENTIFIER = re.compile(r"[!-~]{1,128}")
# Unicode White_Space, matching the Rust contract's str::trim.
_NATIVE_TITLE_TRIM = "\t\n\v\f\r \u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"
_SESSION_INVALID = "beichen.conversation_session_invalid"
_SESSION_DENIED = "beichen.conversation_session_denied"
CONVERSATION_HISTORY_CORRUPT = "beichen.conversation_history_corrupt"
CONVERSATION_HISTORY_UNAVAILABLE = "beichen.conversation_history_unavailable"
_CONVERSATION_HISTORY_LOGICAL_PATH = (
    "runtime_state/beichen_hub/conversation_history.sqlite3"
)
_RECORD_CODEC_CORRUPT = "beichen.conversation_history_record_corrupt"
_QUARANTINE_RECONCILE_LIMIT = 256
_MAX_IDENTIFIER_LENGTH = 128
_MAX_MESSAGE_BYTES = 32_768
_MAX_ATTACHMENTS = 16
_MAX_ATTACHMENT_BYTES = 64 * 1024 * 1024
_MEDIA_KINDS = frozenset({"image", "audio", "video", "file"})
_PROGRESS_KINDS = frozenset({"status", "thinking", "tool_call", "tool_result"})
_PROGRESS_STATES = frozenset({"running", "completed", "failed"})
_TRANSIENT_SQLITE_CODES = frozenset(
    code
    for code in (
        getattr(sqlite3, "SQLITE_BUSY", None),
        getattr(sqlite3, "SQLITE_LOCKED", None),
        getattr(sqlite3, "SQLITE_INTERRUPT", None),
        getattr(sqlite3, "SQLITE_IOERR", None),
        getattr(sqlite3, "SQLITE_FULL", None),
        getattr(sqlite3, "SQLITE_CANTOPEN", None),
        getattr(sqlite3, "SQLITE_PROTOCOL", None),
        getattr(sqlite3, "SQLITE_READONLY", None),
    )
    if isinstance(code, int)
)
_CORRUPT_SQLITE_CODES = frozenset(
    code
    for code in (
        getattr(sqlite3, "SQLITE_ERROR", None),
        getattr(sqlite3, "SQLITE_CORRUPT", None),
        getattr(sqlite3, "SQLITE_NOTADB", None),
        getattr(sqlite3, "SQLITE_FORMAT", None),
        getattr(sqlite3, "SQLITE_SCHEMA", None),
    )
    if isinstance(code, int)
)


class ConversationHistoryStoreError(RuntimeError):
    def __init__(
        self,
        code: str,
        *,
        retryable: bool,
        requires_repair: bool = False,
    ) -> None:
        super().__init__(code)
        self.code = code
        self.retryable = retryable
        self.beichen_requires_repair = requires_repair
        self.beichen_diagnostic_code = code
        self.beichen_start_component = "conversation_history"
        self.beichen_logical_path = _CONVERSATION_HISTORY_LOGICAL_PATH
        self.beichen_failure_stage = "runtime.conversation_history.read"


@dataclass(frozen=True, slots=True)
class _QuarantineEvidence:
    sequence: int
    message_id: str | None
    field_name: str
    payload_sha256: str
    payload_size_bytes: int
    exception_type: str


class ConversationHistoryStore:
    """Durable native-chat index scoped to one person's Sidecar data root."""

    def __init__(
        self,
        data_root: Path,
        *,
        startup_progress: Callable[[str], None] | None = None,
        filename: str = "conversation_history.sqlite3",
    ) -> None:
        state_dir = data_root / "runtime_state" / "beichen_hub"
        state_dir.mkdir(parents=True, exist_ok=True)
        if filename not in {"conversation_history.sqlite3", "framework_conversation_history.sqlite3"}:
            raise ValueError("conversation history filename is invalid")
        self._path = state_dir / filename
        self._framework_targets = filename == "framework_conversation_history.sqlite3"
        self._quarantine_reconcile_lock = threading.Lock()
        self._reconciled_sessions: set[tuple[str, str, str]] = set()
        try:
            with self._connect() as connection:
                last_progress_at = time.monotonic()

                def report_startup_progress() -> int:
                    nonlocal last_progress_at
                    now = time.monotonic()
                    if startup_progress is not None and now - last_progress_at >= 1.0:
                        try:
                            startup_progress("conversation_history.sqlite.progress")
                        except Exception:
                            pass
                        last_progress_at = now
                    return 0

                if startup_progress is not None:
                    connection.set_progress_handler(report_startup_progress, 50_000)
                try:
                    if self._framework_targets:
                        connection.execute("""
                            CREATE TABLE IF NOT EXISTS framework_conversation_targets (
                                workspace_id TEXT NOT NULL,
                                transport TEXT NOT NULL,
                                conversation_kind TEXT NOT NULL,
                                conversation_id TEXT NOT NULL,
                                account_id TEXT,
                                display_label TEXT NOT NULL,
                                observed_at_unix_ms INTEGER NOT NULL,
                                PRIMARY KEY(workspace_id, transport, conversation_kind, conversation_id)
                            )
                        """)
                        connection.executescript("""
                            CREATE TABLE IF NOT EXISTS framework_runs (
                                run_id TEXT PRIMARY KEY,
                                workspace_id TEXT NOT NULL,
                                account_id TEXT NOT NULL,
                                conversation_id TEXT NOT NULL,
                                transport TEXT NOT NULL,
                                request_id TEXT NOT NULL,
                                created_at_unix_ms INTEGER NOT NULL,
                                progress_json TEXT,
                                delivery_error TEXT,
                                delivery_failure_status TEXT,
                                active INTEGER NOT NULL DEFAULT 1,
                                cached_projection_json TEXT
                            );
                            CREATE INDEX IF NOT EXISTS idx_framework_runs_scope
                            ON framework_runs(workspace_id, account_id, conversation_id,
                                              created_at_unix_ms DESC);
                            CREATE TABLE IF NOT EXISTS framework_response_parts (
                                part_id TEXT PRIMARY KEY,
                                response_id TEXT NOT NULL,
                                run_id TEXT NOT NULL,
                                ordinal INTEGER NOT NULL,
                                segment_count INTEGER NOT NULL,
                                platform_message_id TEXT,
                                delivery_status TEXT,
                                error_code TEXT
                            );
                            CREATE INDEX IF NOT EXISTS idx_framework_response_parts
                            ON framework_response_parts(response_id, ordinal);
                            CREATE TABLE IF NOT EXISTS framework_mutations (
                                workspace_id TEXT NOT NULL,
                                account_id TEXT NOT NULL,
                                mutation_id TEXT NOT NULL,
                                fingerprint TEXT NOT NULL,
                                result_json TEXT NOT NULL,
                                PRIMARY KEY(workspace_id, account_id, mutation_id)
                            );
                        """)
                        framework_columns = {str(row["name"]) for row in connection.execute("PRAGMA table_info(framework_runs)")}
                        if "active" not in framework_columns:
                            connection.execute("ALTER TABLE framework_runs ADD COLUMN active INTEGER NOT NULL DEFAULT 1")
                        if "cached_projection_json" not in framework_columns:
                            connection.execute("ALTER TABLE framework_runs ADD COLUMN cached_projection_json TEXT")
                        if "delivery_failure_status" not in framework_columns:
                            connection.execute("ALTER TABLE framework_runs ADD COLUMN delivery_failure_status TEXT")
                        part_columns = {str(row["name"]) for row in connection.execute("PRAGMA table_info(framework_response_parts)")}
                        if "delivery_status" not in part_columns:
                            connection.execute("ALTER TABLE framework_response_parts ADD COLUMN delivery_status TEXT")
                        if "error_code" not in part_columns:
                            connection.execute("ALTER TABLE framework_response_parts ADD COLUMN error_code TEXT")
                        connection.execute("CREATE INDEX IF NOT EXISTS idx_framework_runs_active ON framework_runs(workspace_id, account_id, conversation_id, active)")
                        connection.execute("CREATE INDEX IF NOT EXISTS idx_framework_runs_request ON framework_runs(workspace_id, account_id, conversation_id, request_id)")
                    connection.executescript(
                        """
                PRAGMA journal_mode = WAL;
                CREATE TABLE IF NOT EXISTS conversation_sessions (
                    workspace_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    preview TEXT NOT NULL,
                    created_at_unix_ms INTEGER NOT NULL,
                    updated_at_unix_ms INTEGER NOT NULL,
                    last_message_sequence INTEGER NOT NULL DEFAULT 0,
                    message_count INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(workspace_id, actor_id, session_id)
                );
                CREATE INDEX IF NOT EXISTS idx_conversation_sessions_recent
                ON conversation_sessions(
                    workspace_id, actor_id, last_message_sequence DESC
                );
                CREATE TABLE IF NOT EXISTS conversation_messages (
                    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                    message_id TEXT NOT NULL UNIQUE,
                    workspace_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    request_id TEXT NOT NULL,
                    role TEXT NOT NULL CHECK(role IN ('user', 'assistant', 'system')),
                    text TEXT NOT NULL,
                    attachments_json TEXT NOT NULL,
                    progress_json TEXT NOT NULL DEFAULT '[]',
                    blocks_json TEXT NOT NULL DEFAULT '[]',
                    created_at_unix_ms INTEGER NOT NULL,
                    FOREIGN KEY(workspace_id, actor_id, session_id)
                        REFERENCES conversation_sessions(
                            workspace_id, actor_id, session_id
                        )
                );
                CREATE INDEX IF NOT EXISTS idx_conversation_messages_page
                ON conversation_messages(
                    workspace_id, actor_id, session_id, sequence DESC
                );
                CREATE TABLE IF NOT EXISTS conversation_history_quarantine (
                    workspace_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    sequence INTEGER NOT NULL,
                    message_id TEXT,
                    field_name TEXT NOT NULL,
                    reason_code TEXT NOT NULL,
                    payload_sha256 TEXT NOT NULL,
                    payload_size_bytes INTEGER NOT NULL,
                    exception_type TEXT NOT NULL,
                    first_observed_at_unix_ms INTEGER NOT NULL,
                    last_validated_at_unix_ms INTEGER,
                    resolved_at_unix_ms INTEGER,
                    resolution TEXT,
                    PRIMARY KEY(
                        workspace_id, actor_id, session_id, sequence,
                        field_name, payload_sha256
                    )
                );
                        """
                    )
                    if not self._framework_targets:
                        connection.executescript(
                            """
                            CREATE TABLE IF NOT EXISTS conversation_native_sessions (
                                source_workspace_id TEXT NOT NULL,
                                actor_id TEXT NOT NULL,
                                session_id TEXT NOT NULL,
                                title TEXT NOT NULL,
                                state TEXT NOT NULL CHECK(state IN ('open', 'closed')),
                                revision INTEGER NOT NULL,
                                created_at_unix_ms INTEGER NOT NULL,
                                updated_at_unix_ms INTEGER NOT NULL,
                                PRIMARY KEY(actor_id, session_id)
                            );
                            CREATE INDEX IF NOT EXISTS idx_conversation_native_sessions_directory
                            ON conversation_native_sessions(
                                source_workspace_id, actor_id, state,
                                created_at_unix_ms DESC, session_id DESC
                            );
                            CREATE TABLE IF NOT EXISTS conversation_native_session_mutations (
                                source_workspace_id TEXT NOT NULL,
                                actor_id TEXT NOT NULL,
                                mutation_id TEXT NOT NULL,
                                request_json TEXT NOT NULL,
                                receipt_json TEXT NOT NULL,
                                PRIMARY KEY(source_workspace_id, actor_id, mutation_id)
                            );
                            """
                        )
                    columns = {
                        str(row["name"])
                        for row in connection.execute(
                            "PRAGMA table_info(conversation_messages)"
                        ).fetchall()
                    }
                    if "progress_json" not in columns:
                        connection.execute(
                            "ALTER TABLE conversation_messages "
                            "ADD COLUMN progress_json TEXT NOT NULL DEFAULT '[]'"
                        )
                    if "blocks_json" not in columns:
                        connection.execute(
                            "ALTER TABLE conversation_messages "
                            "ADD COLUMN blocks_json TEXT NOT NULL DEFAULT '[]'"
                        )
                    self._migrate_system_message_role(connection)
                    if not self._framework_targets:
                        connection.execute("""CREATE TABLE IF NOT EXISTS conversation_native_public_citations (
                            message_sequence INTEGER PRIMARY KEY REFERENCES conversation_messages(sequence) ON DELETE CASCADE,
                            source_workspace_id TEXT NOT NULL,
                            text_sha256 TEXT NOT NULL,
                            citations_json TEXT NOT NULL
                        )""")
                    quarantine_columns = {
                        str(row["name"])
                        for row in connection.execute(
                            "PRAGMA table_info(conversation_history_quarantine)"
                        ).fetchall()
                    }
                    if "last_validated_at_unix_ms" not in quarantine_columns:
                        connection.execute(
                            "ALTER TABLE conversation_history_quarantine "
                            "ADD COLUMN last_validated_at_unix_ms INTEGER"
                        )
                    if "resolved_at_unix_ms" not in quarantine_columns:
                        connection.execute(
                            "ALTER TABLE conversation_history_quarantine "
                            "ADD COLUMN resolved_at_unix_ms INTEGER"
                        )
                    if "resolution" not in quarantine_columns:
                        connection.execute(
                            "ALTER TABLE conversation_history_quarantine "
                            "ADD COLUMN resolution TEXT"
                        )
                    connection.execute(
                        "CREATE INDEX IF NOT EXISTS "
                        "idx_conversation_history_quarantine_active "
                        "ON conversation_history_quarantine("
                        "resolved_at_unix_ms, last_validated_at_unix_ms, "
                        "workspace_id, actor_id, session_id, sequence)"
                    )
                finally:
                    connection.set_progress_handler(None, 0)
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="initialize") from exc

    @staticmethod
    def _migrate_system_message_role(connection: sqlite3.Connection) -> None:
        definition = connection.execute(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='conversation_messages'"
        ).fetchone()
        if definition is None or "'system'" in definition["sql"]:
            return
        columns = tuple(row["name"] for row in connection.execute("PRAGMA table_info(conversation_messages)"))
        expected = (
            "sequence", "message_id", "workspace_id", "actor_id", "session_id",
            "request_id", "role", "text", "attachments_json", "progress_json",
            "blocks_json", "created_at_unix_ms",
        )
        if set(columns) != set(expected):
            raise sqlite3.DatabaseError("unexpected history schema for system-role migration")
        # Rebuild the CHECK constraint transactionally, retaining every identity,
        # message sequence, payload and session index from the old native history.
        connection.execute("SAVEPOINT history_system_role")
        try:
            sequence_row = connection.execute(
                "SELECT seq FROM sqlite_sequence WHERE name='conversation_messages'"
            ).fetchone()
            connection.execute("""
                CREATE TABLE conversation_messages_system_role (
                    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                    message_id TEXT NOT NULL UNIQUE,
                    workspace_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    request_id TEXT NOT NULL,
                    role TEXT NOT NULL CHECK(role IN ('user', 'assistant', 'system')),
                    text TEXT NOT NULL,
                    attachments_json TEXT NOT NULL,
                    progress_json TEXT NOT NULL DEFAULT '[]',
                    blocks_json TEXT NOT NULL DEFAULT '[]',
                    created_at_unix_ms INTEGER NOT NULL,
                    FOREIGN KEY(workspace_id, actor_id, session_id)
                        REFERENCES conversation_sessions(workspace_id, actor_id, session_id)
                )
            """)
            names = ", ".join(expected)
            connection.execute(
                f"INSERT INTO conversation_messages_system_role ({names}) "
                f"SELECT {names} FROM conversation_messages"
            )
            connection.execute("DROP TABLE conversation_messages")
            connection.execute("ALTER TABLE conversation_messages_system_role RENAME TO conversation_messages")
            if sequence_row is not None:
                if connection.execute(
                    "UPDATE sqlite_sequence SET seq=MAX(seq, ?) WHERE name='conversation_messages'",
                    (sequence_row["seq"],),
                ).rowcount == 0:
                    connection.execute(
                        "INSERT INTO sqlite_sequence(name, seq) VALUES('conversation_messages', ?)",
                        (sequence_row["seq"],),
                    )
            connection.execute("""
                CREATE INDEX idx_conversation_messages_page
                ON conversation_messages(workspace_id, actor_id, session_id, sequence DESC)
            """)
            connection.execute("RELEASE SAVEPOINT history_system_role")
        except BaseException:
            connection.execute("ROLLBACK TO SAVEPOINT history_system_role")
            connection.execute("RELEASE SAVEPOINT history_system_role")
            raise

    def remember_framework_target(self, *, workspace_id: str, transport: str,
                                  conversation_kind: str, conversation_id: str,
                                  account_id: str | None, display_label: str,
                                  observed_at_unix_ms: int) -> None:
        if not self._framework_targets:
            raise ValueError("framework history is required")
        with self._connect() as connection:
            connection.execute("""
                INSERT INTO framework_conversation_targets
                    (workspace_id, transport, conversation_kind, conversation_id,
                     account_id, display_label, observed_at_unix_ms)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(workspace_id, transport, conversation_kind, conversation_id)
                DO UPDATE SET display_label=excluded.display_label,
                              observed_at_unix_ms=MAX(observed_at_unix_ms, excluded.observed_at_unix_ms)
            """, (workspace_id, transport, conversation_kind, conversation_id,
                  account_id, display_label, observed_at_unix_ms))

    def list_framework_targets(self) -> tuple[dict[str, Any], ...]:
        if not self._framework_targets:
            raise ValueError("framework history is required")
        with self._connect() as connection:
            return tuple(dict(row) for row in connection.execute("""
                SELECT workspace_id, transport, conversation_kind, conversation_id,
                       account_id, display_label
                FROM framework_conversation_targets
                ORDER BY observed_at_unix_ms DESC LIMIT 1000
            """).fetchall())

    def remember_framework_run(self, *, run_id: str, workspace_id: str, account_id: str,
                               conversation_id: str, transport: str, request_id: str,
                               created_at_unix_ms: int) -> None:
        with self._connect() as connection:
            connection.execute("""
                INSERT OR IGNORE INTO framework_runs
                    (run_id, workspace_id, account_id, conversation_id, transport,
                     request_id, created_at_unix_ms)
                VALUES (?, ?, ?, ?, ?, ?, ?)
            """, (run_id, workspace_id, account_id, conversation_id, transport,
                  request_id, created_at_unix_ms))

    def framework_runs(self, *, workspace_id: str, account_id: str,
                       conversation_id: str, request_ids: list[str] | None = None,
                       cursor: int | None = None) -> tuple[dict[str, Any], ...]:
        request_ids = request_ids or []
        cursor_clause = " AND rowid < ?" if cursor is not None else ""
        scope = (workspace_id, account_id, conversation_id)
        page_size = HISTORY_PAGE_SIZE + 1
        active_parameters = (*scope, *((cursor,) if cursor is not None else ()), page_size)
        active_query = f"""
            SELECT rowid AS run_sequence FROM framework_runs
            WHERE workspace_id = ? AND account_id = ? AND conversation_id = ?
              AND active = 1 {cursor_clause}
            ORDER BY rowid DESC LIMIT ?
        """
        if request_ids:
            request_query = f"""
                SELECT rowid AS run_sequence FROM framework_runs
                WHERE workspace_id = ? AND account_id = ? AND conversation_id = ?
                  AND request_id IN ({','.join('?' for _ in request_ids)}) {cursor_clause}
                ORDER BY rowid DESC LIMIT ?
            """
            selected_query = "SELECT run_sequence FROM active_rows UNION SELECT run_sequence FROM request_rows ORDER BY run_sequence DESC LIMIT ?"
            request_cte = f", request_rows AS ({request_query})"
            parameters = (*active_parameters, *scope, *request_ids,
                          *((cursor,) if cursor is not None else ()), page_size, page_size)
        else:
            selected_query = "SELECT run_sequence FROM active_rows"
            request_cte = ""
            parameters = active_parameters
        with self._connect() as connection:
            return tuple(dict(row) for row in connection.execute(f"""
                WITH active_rows AS ({active_query}) {request_cte},
                     selected_rows AS ({selected_query})
                SELECT r.rowid AS run_sequence, r.* FROM framework_runs r
                JOIN selected_rows s ON s.run_sequence = r.rowid
                ORDER BY r.rowid DESC
            """, parameters).fetchall())

    def cache_framework_run(self, run_id: str, projection: dict) -> None:
        with self._connect() as connection:
            connection.execute("UPDATE framework_runs SET active = 0, cached_projection_json = ? WHERE run_id = ?",
                               (json.dumps(projection, ensure_ascii=False), run_id))

    def invalidate_framework_run(self, run_id: str) -> None:
        with self._connect() as connection:
            connection.execute("UPDATE framework_runs SET active = 1, cached_projection_json = NULL WHERE run_id = ?",
                               (run_id,))

    def framework_progress(self, run_id: str, progress: dict[str, Any]) -> None:
        with self._connect() as connection:
            connection.execute("UPDATE framework_runs SET progress_json = ?, active = 1, cached_projection_json = NULL WHERE run_id = ?",
                               (json.dumps(progress, ensure_ascii=False), run_id))

    def framework_delivery_error(self, run_id: str, error_code: str,
                                 delivery_status: str = "failed") -> None:
        with self._connect() as connection:
            connection.execute("UPDATE framework_runs SET delivery_error = ?, delivery_failure_status = ?, active = 1, cached_projection_json = NULL WHERE run_id = ?",
                               (error_code, delivery_status, run_id))

    def framework_response_parts(self, response_id: str) -> tuple[dict[str, Any], ...]:
        with self._connect() as connection:
            return tuple(dict(row) for row in connection.execute("""
                SELECT * FROM framework_response_parts WHERE response_id = ? ORDER BY ordinal
            """, (response_id,)).fetchall())

    def record_framework_part(self, *, part_id: str, response_id: str, run_id: str,
                              ordinal: int, segment_count: int,
                              platform_message_id: str) -> None:
        with self._connect() as connection:
            connection.execute("""
                INSERT OR IGNORE INTO framework_response_parts
                    (part_id, response_id, run_id, ordinal, segment_count, platform_message_id)
                VALUES (?, ?, ?, ?, ?, ?)
            """, (part_id, response_id, run_id, ordinal, segment_count, platform_message_id))

    def framework_message_parts(self, message_ids: list[str]) -> dict[str, dict[str, Any]]:
        if not message_ids:
            return {}
        with self._connect() as connection:
            return {row["platform_message_id"]: {
                "response_id": row["response_id"], "response_ordinal": row["ordinal"],
                "response_segment_count": row["segment_count"],
                **({"response_delivery_status": row["delivery_status"], "response_error_code": row["error_code"]}
                   if row["delivery_status"] is not None else {}),
            } for row in connection.execute(
                "SELECT * FROM framework_response_parts WHERE platform_message_id IN ("
                + ",".join("?" for _ in message_ids) + ")", message_ids,
            ).fetchall()}

    def framework_publication_status(self, response_id: str, status: str,
                                     error_code: str | None = None) -> None:
        with self._connect() as connection:
            connection.execute("UPDATE framework_response_parts SET delivery_status = ?, error_code = ? WHERE response_id = ?",
                               (status, error_code, response_id))

    def framework_message_cursor(self, message_id: str) -> int:
        with self._connect() as connection:
            row = connection.execute("SELECT sequence FROM conversation_messages WHERE message_id = ?", (message_id,)).fetchone()
            return int(row[0])

    def framework_part_request_ids(self, message_ids: list[str]) -> list[str]:
        if not message_ids:
            return []
        with self._connect() as connection:
            return [row[0] for row in connection.execute(
                "SELECT DISTINCT r.request_id FROM framework_runs r JOIN framework_response_parts p ON p.run_id = r.run_id "
                "WHERE p.platform_message_id IN (" + ",".join("?" for _ in message_ids) + ")", message_ids,
            ).fetchall()]

    def framework_mutation(self, *, workspace_id: str, account_id: str,
                           mutation_id: str) -> dict[str, Any] | None:
        with self._connect() as connection:
            row = connection.execute("""
                SELECT fingerprint, result_json FROM framework_mutations
                WHERE workspace_id = ? AND account_id = ? AND mutation_id = ?
            """, (workspace_id, account_id, mutation_id)).fetchone()
            return None if row is None else {
                "fingerprint": row["fingerprint"], "result": json.loads(row["result_json"]),
            }

    def record_framework_mutation(self, *, workspace_id: str, account_id: str,
                                  mutation_id: str, fingerprint: str, result: dict) -> None:
        with self._connect() as connection:
            connection.execute("""
                INSERT OR IGNORE INTO framework_mutations
                    (workspace_id, account_id, mutation_id, fingerprint, result_json)
                VALUES (?, ?, ?, ?, ?)
            """, (workspace_id, account_id, mutation_id, fingerprint,
                  json.dumps(result, ensure_ascii=False)))

    def list_native_sessions(
        self, *, source_workspace_id: str, actor_id: str, request: dict[str, Any],
    ) -> dict[str, Any]:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if not isinstance(request, dict) or request.keys() != {"state", "cursor"}:
            raise ValueError(_SESSION_INVALID)
        state, cursor = request["state"], request["cursor"]
        if state not in ("open", "closed"):
            raise ValueError(_SESSION_INVALID)
        parameters: tuple[Any, ...] = (source_workspace_id, actor_id, state)
        before = ""
        if cursor is not None:
            match = re.fullmatch(r"([0-9]{1,16}):(.+)", cursor) if isinstance(cursor, str) else None
            if match is None or not _NATIVE_SESSION_ID.fullmatch(match[2]):
                raise ValueError(_SESSION_INVALID)
            before = "AND (created_at_unix_ms, session_id) < (?, ?)"
            parameters += (int(match[1]), match[2])
        rows = self._read_all(
            f"""SELECT * FROM conversation_native_sessions
                WHERE source_workspace_id = ? AND actor_id = ? AND state = ? {before}
                ORDER BY created_at_unix_ms DESC, session_id DESC LIMIT ?""",
            (*parameters, HISTORY_PAGE_SIZE + 1),
        )
        page = rows[:HISTORY_PAGE_SIZE]
        return {
            "sessions": [_native_session_summary(row) for row in page],
            "next_cursor": (
                f"{page[-1]['created_at_unix_ms']}:{page[-1]['session_id']}"
                if len(rows) > HISTORY_PAGE_SIZE else None
            ),
        }

    def mutate_native_session(
        self, *, source_workspace_id: str, actor_id: str, operation: str,
        request: dict[str, Any],
    ) -> dict[str, Any]:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        canonical = _canonical_native_session_mutation(source_workspace_id, operation, request)
        request_json = json.dumps(canonical, sort_keys=True, separators=(",", ":"))
        mutation_id = canonical["mutation_id"]
        owner = (source_workspace_id, actor_id)
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                existing = connection.execute(
                    """SELECT request_json, receipt_json FROM conversation_native_session_mutations
                       WHERE source_workspace_id = ? AND actor_id = ? AND mutation_id = ?""",
                    (*owner, mutation_id),
                ).fetchone()
                if existing is not None:
                    if request_json != existing["request_json"]:
                        raise ValueError("beichen.conversation_session_mutation_conflict")
                    return json.loads(existing["receipt_json"])

                now_ms = int(time.time() * 1000)
                if operation == "create":
                    stamp = time.strftime("%y%m%d%H%M%S", time.localtime(now_ms / 1000))
                    session_id = stamp
                    suffix = 0
                    history_owner = (DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id)
                    while connection.execute(
                        """SELECT 1 FROM conversation_sessions
                           WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                           UNION ALL SELECT 1 FROM conversation_native_sessions
                           WHERE actor_id = ? AND session_id = ? LIMIT 1""",
                        (*history_owner, session_id, actor_id, session_id),
                    ).fetchone() is not None:
                        suffix += 1
                        session_id = f"{stamp}-{suffix}"
                    title = canonical["title"]
                    connection.execute(
                        """INSERT INTO conversation_native_sessions
                           VALUES (?, ?, ?, ?, 'open', 1, ?, ?)""",
                        (*owner, session_id, title, now_ms, now_ms),
                    )
                    connection.execute(
                        """INSERT INTO conversation_sessions(
                               workspace_id, actor_id, session_id, title, preview,
                               created_at_unix_ms, updated_at_unix_ms
                           ) VALUES (?, ?, ?, ?, '', ?, ?)""",
                        (*history_owner, session_id, title, now_ms, now_ms),
                    )
                else:
                    session_id = canonical["session"]["conversation_id"]
                    row = self._require_open_native_session(connection, *owner, session_id)
                    if row["revision"] != canonical["expected_revision"]:
                        raise ValueError("beichen.conversation_session_revision_conflict")
                    connection.execute(
                        """UPDATE conversation_native_sessions
                           SET title = ?, state = ?, revision = revision + 1,
                               updated_at_unix_ms = MAX(updated_at_unix_ms, ?)
                           WHERE source_workspace_id = ? AND actor_id = ? AND session_id = ?""",
                        (canonical.get("title", row["title"]),
                         "closed" if operation == "close" else "open", now_ms, *owner, session_id),
                    )
                    if operation == "close":
                        connection.execute(
                            """DELETE FROM conversation_native_public_citations WHERE source_workspace_id = ?
                               AND message_sequence IN (SELECT sequence FROM conversation_messages
                                   WHERE workspace_id = ? AND actor_id = ? AND session_id = ?)""",
                            (source_workspace_id, DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id),
                        )
                row = connection.execute(
                    """SELECT * FROM conversation_native_sessions
                       WHERE source_workspace_id = ? AND actor_id = ? AND session_id = ?""",
                    (*owner, session_id),
                ).fetchone()
                receipt = {"mutation_id": mutation_id, "session": _native_session_summary(row)}
                connection.execute(
                    """INSERT INTO conversation_native_session_mutations VALUES (?, ?, ?, ?, ?)""",
                    (*owner, mutation_id, request_json, json.dumps(receipt, separators=(",", ":"))),
                )
                return receipt
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="session_mutation") from exc

    def require_open_native_session(
        self, *, source_workspace_id: str, actor_id: str, session_id: str,
    ) -> None:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if not _valid_native_session_identifier(session_id):
            raise ValueError(_SESSION_INVALID)
        try:
            with self._connect() as connection:
                self._require_open_native_session(connection, source_workspace_id, actor_id, session_id)
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="session_admission") from exc

    @staticmethod
    def _native_citable_message(connection, *, actor_id: str, session_id: str, request_id: str):
        return connection.execute(
            """SELECT message.sequence, message.blocks_json FROM conversation_messages AS message
               WHERE message.message_id = ? AND message.request_id = ? AND message.role = 'assistant'
                 AND message.workspace_id = ? AND message.actor_id = ? AND message.session_id = ?
                 AND length(CAST(message.blocks_json AS BLOB)) <= 524288
                 AND NOT EXISTS (SELECT 1 FROM conversation_history_quarantine AS quarantine
                     WHERE quarantine.workspace_id = message.workspace_id AND quarantine.actor_id = message.actor_id
                       AND quarantine.session_id = message.session_id AND quarantine.sequence = message.sequence
                       AND quarantine.resolved_at_unix_ms IS NULL)""",
            (f"{request_id}:assistant", request_id, DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id),
        ).fetchone()

    def record_native_public_citations(
        self, *, source_workspace_id: str, actor_id: str, session_id: str, request_id: str,
        delivered_text: str, citations: list[dict[str, str]],
    ) -> None:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if not all(map(_valid_native_session_identifier, (session_id, request_id))):
            raise ValueError(_SESSION_INVALID)
        text, rows = confirmed_native_text(delivered_text), citation_rows(citations)
        if text is None or not rows:
            return
        encoded = json.dumps(rows, separators=(",", ":"))
        if len(encoded) > MAX_CITATION_RECORD_BYTES:
            return
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                self._require_open_native_session(connection, source_workspace_id, actor_id, session_id)
                message = self._native_citable_message(connection, actor_id=actor_id, session_id=session_id, request_id=request_id)
                if message is not None and native_final_text_block(json.loads(message["blocks_json"])) == text:
                    connection.execute(
                        """INSERT OR IGNORE INTO conversation_native_public_citations
                           (message_sequence, source_workspace_id, text_sha256, citations_json) VALUES (?, ?, ?, ?)""",
                        (message["sequence"], source_workspace_id, native_text_sha256(text), encoded),
                    )
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="native_citations_write") from exc

    def native_public_citations(
        self, *, source_workspace_id: str, actor_id: str, session_id: str, request_id: str, text_sha256: str,
    ) -> list[dict[str, str]]:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if (not all(map(_valid_native_session_identifier, (session_id, request_id)))
                or not isinstance(text_sha256, str) or re.fullmatch(r"[a-f0-9]{64}", text_sha256) is None):
            raise ValueError(_SESSION_INVALID)
        try:
            with self._connect() as connection:
                connection.execute("BEGIN")
                self._require_open_native_session(connection, source_workspace_id, actor_id, session_id)
                message = self._native_citable_message(connection, actor_id=actor_id, session_id=session_id, request_id=request_id)
                if message is None or (text := native_final_text_block(json.loads(message["blocks_json"]))) is None:
                    return []
                if native_text_sha256(text) != text_sha256:
                    return []
                row = connection.execute(
                    """SELECT citations_json FROM conversation_native_public_citations WHERE message_sequence = ?
                       AND source_workspace_id = ? AND text_sha256 = ? AND length(citations_json) <= ?""",
                    (message["sequence"], source_workspace_id, text_sha256, MAX_CITATION_RECORD_BYTES),
                ).fetchone()
                return citation_rows(json.loads(row["citations_json"])) if row is not None else []
        except (ValueError, RecursionError):
            return []
        except sqlite3.Error as exc:
            raise _sqlite_store_error(exc, operation="native_citations_read") from exc

    def native_dialogue_before(
        self, *, source_workspace_id: str, actor_id: str, session_id: str,
        request_id: str, limit: int,
    ) -> list[dict[str, Any]]:
        """Read the exact open chat, before its already-persisted current input."""
        if (
            self._framework_targets
            or not all(map(_valid_native_session_identifier, (source_workspace_id, actor_id, session_id)))
            or not _valid_history_identifier(request_id)
            or not 1 <= limit <= 50
        ):
            return []
        rows = self._read_all(
            """SELECT message.message_id, message.request_id, message.role, message.text,
                      message.created_at_unix_ms,
                      CASE WHEN length(CAST(message.attachments_json AS BLOB)) <= 65536
                        THEN message.attachments_json ELSE '[]' END AS attachments_json
               FROM conversation_messages AS message
               JOIN conversation_native_sessions AS session
                 ON session.actor_id = message.actor_id AND session.session_id = message.session_id
               WHERE message.workspace_id = ? AND message.actor_id = ? AND message.session_id = ?
                 AND session.source_workspace_id = ? AND session.state = 'open'
                 AND message.role IN ('user', 'assistant')
                 AND length(CAST(message.text AS BLOB)) <= ?
                 AND message.sequence < (
                   SELECT current.sequence FROM conversation_messages AS current
                   WHERE current.workspace_id = message.workspace_id AND current.actor_id = message.actor_id
                     AND current.session_id = message.session_id AND current.role = 'user'
                     AND current.message_id = ? AND current.request_id = ?)
                 AND NOT EXISTS (
                   SELECT 1 FROM conversation_history_quarantine AS quarantine
                   WHERE quarantine.workspace_id = message.workspace_id AND quarantine.actor_id = message.actor_id
                     AND quarantine.session_id = message.session_id AND quarantine.sequence = message.sequence
                     AND quarantine.resolved_at_unix_ms IS NULL)
               ORDER BY message.sequence DESC LIMIT ?""",
            (DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id, source_workspace_id,
             _MAX_MESSAGE_BYTES, f"{request_id}:user", request_id, limit),
        )
        messages = []
        for row in rows:
            if (
                not _valid_history_identifier(row["message_id"])
                or not _valid_history_identifier(row["request_id"])
                or not isinstance(row["text"], str)
                or not isinstance(row["created_at_unix_ms"], int)
                or row["created_at_unix_ms"] < 0
            ):
                continue
            try:
                headers = json.loads(row["attachments_json"])
            except (TypeError, ValueError):
                headers = []
            messages.append({
                "role": row["role"], "request_id": row["request_id"], "text": row["text"],
                "attachment_ids": {
                    entry["attachment_id"] for entry in headers[:_MAX_ATTACHMENTS]
                    if isinstance(entry, dict) and _valid_history_attachment(entry)
                } if isinstance(headers, list) else set(),
            })
        return messages

    def native_user_attachment_requests_before(
        self, *, source_workspace_id: str, actor_id: str, session_id: str,
        request_id: str, attachment_id: str,
    ) -> list[str]:
        """Resolve an exact previous user attachment, never another chat or a name match."""
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if not _valid_native_session_identifier(session_id) or not all(
            map(_valid_history_identifier, (request_id, attachment_id))
        ):
            raise ValueError(_SESSION_INVALID)
        try:
            with self._connect() as connection:
                self._require_open_native_session(connection, source_workspace_id, actor_id, session_id)
                rows = connection.execute(
                    """SELECT message.request_id FROM conversation_messages AS message
                       WHERE message.workspace_id = ? AND message.actor_id = ? AND message.session_id = ?
                         AND message.role = 'user' AND message.sequence < (
                           SELECT current.sequence FROM conversation_messages AS current
                           WHERE current.workspace_id = message.workspace_id AND current.actor_id = message.actor_id
                             AND current.session_id = message.session_id AND current.role = 'user'
                             AND current.message_id = ? AND current.request_id = ?)
                         AND NOT EXISTS (
                           SELECT 1 FROM conversation_history_quarantine AS quarantine
                           WHERE quarantine.workspace_id = message.workspace_id AND quarantine.actor_id = message.actor_id
                             AND quarantine.session_id = message.session_id AND quarantine.sequence = message.sequence
                             AND quarantine.resolved_at_unix_ms IS NULL)
                         AND EXISTS (
                           SELECT 1 FROM json_each(CASE
                             WHEN length(CAST(message.attachments_json AS BLOB)) <= 65536
                               AND json_valid(message.attachments_json) THEN message.attachments_json ELSE '[]' END
                           ) AS attachment
                           WHERE CASE WHEN attachment.type = 'object'
                             THEN json_extract(attachment.value, '$.attachment_id') END = ?)
                       ORDER BY message.sequence DESC LIMIT 2""",
                    (DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id,
                     f"{request_id}:user", request_id, attachment_id),
                ).fetchall()
            return [row["request_id"] for row in rows if _valid_history_identifier(row["request_id"])]
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="session_admission") from exc

    def require_native_message_attachment(
        self, *, source_workspace_id: str, actor_id: str, session_id: str,
        request_id: str, attachment_id: str, original_role: str | None = None,
    ) -> None:
        self._validate_native_session_scope(source_workspace_id, actor_id)
        if not _valid_native_session_identifier(session_id) or not all(
            map(_valid_history_identifier, (request_id, attachment_id))
        ):
            raise ValueError(_SESSION_INVALID)
        try:
            with self._connect() as connection:
                # Model history also proves the originally admitted workspace and
                # request. Only that internal caller can read pre-directory rows.
                registered = connection.execute(
                    "SELECT 1 FROM conversation_native_sessions WHERE actor_id = ? AND session_id = ?",
                    (actor_id, session_id),
                ).fetchone() if original_role in {"user", "assistant"} else True
                if registered:
                    self._require_open_native_session(connection, source_workspace_id, actor_id, session_id)
                rows = connection.execute(
                    """SELECT message.attachments_json FROM conversation_messages AS message
                       WHERE message.workspace_id = ? AND message.actor_id = ?
                         AND message.session_id = ? AND message.request_id = ?
                         AND (? IS NULL OR message.role = ?)
                         AND NOT EXISTS (
                           SELECT 1 FROM conversation_history_quarantine AS quarantine
                           WHERE quarantine.workspace_id = message.workspace_id
                             AND quarantine.actor_id = message.actor_id
                             AND quarantine.session_id = message.session_id
                             AND quarantine.sequence = message.sequence
                             AND quarantine.resolved_at_unix_ms IS NULL)
                    """,
                    (DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id, request_id,
                     original_role, original_role),
                )
                for row in rows:
                    attachments = json.loads(row["attachments_json"])
                    if isinstance(attachments, list) and any(
                        isinstance(item, dict) and item.get("attachment_id") == attachment_id
                        and _valid_history_attachment(item) for item in attachments
                    ):
                        return
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="session_admission") from exc
        except json.JSONDecodeError:
            pass
        raise ValueError(_SESSION_DENIED)

    def _validate_native_session_scope(self, source_workspace_id: str, actor_id: str) -> None:
        if self._framework_targets or not all(map(_valid_native_session_identifier, (source_workspace_id, actor_id))):
            raise ValueError(_SESSION_DENIED)

    @staticmethod
    def _require_open_native_session(
        connection: sqlite3.Connection, source_workspace_id: str, actor_id: str, session_id: str,
    ) -> sqlite3.Row:
        row = connection.execute(
            """SELECT * FROM conversation_native_sessions WHERE actor_id = ? AND session_id = ?""",
            (actor_id, session_id),
        ).fetchone()
        if row is not None:
            if row["source_workspace_id"] != source_workspace_id:
                raise ValueError(_SESSION_DENIED)
            if row["state"] == "open":
                return row
        elif connection.execute(
            """SELECT 1 FROM conversation_sessions
               WHERE workspace_id = ? AND actor_id = ? AND session_id = ?""",
            (DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id, session_id),
        ).fetchone() is None:
            raise ValueError("beichen.conversation_session_not_found")
        # Pre-directory history remains readable without promoting it to an open chat.
        raise ValueError("beichen.conversation_session_closed")

    def record_message(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        message_id: str,
        request_id: str,
        role: str,
        text: str,
        attachments: list[dict[str, Any]],
        progress: list[dict[str, Any]] | None = None,
        blocks: list[dict[str, Any]] | None = None,
        created_at_unix_ms: int | None = None,
        update_existing: bool = False,
    ) -> None:
        try:
            self._record_message(
                workspace_id=workspace_id,
                actor_id=actor_id,
                session_id=session_id,
                message_id=message_id,
                request_id=request_id,
                role=role,
                text=text,
                attachments=attachments,
                progress=progress,
                blocks=blocks,
                created_at_unix_ms=created_at_unix_ms,
                update_existing=update_existing,
            )
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="write") from exc

    def record_outbound_assistant_message(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        intent_id: str,
        text: str,
        created_at_unix_ms: int | None = None,
    ) -> str:
        message_id = f"{intent_id}:assistant"
        self.record_message(
            workspace_id=workspace_id,
            actor_id=actor_id,
            session_id=session_id,
            message_id=message_id,
            request_id=intent_id,
            role="assistant",
            text=text,
            attachments=[],
            blocks=[{"kind": "text", "text": text}],
            created_at_unix_ms=created_at_unix_ms,
        )
        return message_id

    def record_messages(self, messages: list[dict[str, Any]]) -> None:
        """Commit one already-published ordered response as a single history batch."""
        try:
            with self._connect() as connection:
                connection.execute("BEGIN IMMEDIATE")
                for message in messages:
                    self._record_message(**message, connection=connection)
                connection.commit()
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="write") from exc

    def framework_media_reference(self, *, workspace_id: str, actor_id: str,
                                  session_id: str, message_id: str, media_id: str) -> dict | None:
        rows = self._read_all(
            "SELECT attachments_json FROM conversation_messages "
            "WHERE workspace_id=? AND actor_id=? AND session_id=? AND message_id=?",
            [workspace_id, actor_id, session_id, message_id],
        )
        if not rows:
            return None
        try:
            for attachment in json.loads(rows[0]["attachments_json"]):
                ref = attachment.get("media_ref")
                if isinstance(ref, dict) and ref.get("media_id") == media_id:
                    return {"attachment_id": attachment["attachment_id"], "media_ref": ref}
        except (ValueError, TypeError, KeyError) as error:
            raise ConversationHistoryStoreError(CONVERSATION_HISTORY_CORRUPT,
                retryable=False, requires_repair=True) from error
        return None

    def system_message_text(
        self, *, workspace_id: str, actor_id: str, session_id: str, message_id: str
    ) -> str | None:
        """Exact local receipt lookup for a frozen notice, not a model-history read."""
        try:
            with self._connect() as connection:
                row = connection.execute(
                    "SELECT text FROM conversation_messages WHERE workspace_id=? AND actor_id=? "
                    "AND session_id=? AND message_id=? AND role='system'",
                    (workspace_id, actor_id, session_id, message_id),
                ).fetchone()
            if row is None:
                return None
            text = row["text"]
            if not isinstance(text, str) or len(text.encode("utf-8")) > _MAX_MESSAGE_BYTES:
                raise ConversationHistoryStoreError(CONVERSATION_HISTORY_CORRUPT, retryable=False, requires_repair=True)
            return text
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as error:
            raise _sqlite_store_error(error, operation="read") from error

    def native_assistant_attachment_headers(
        self, *, source_workspace_id: str, history_workspace_id: str, actor_id: str,
        session_id: str, request_id: str,
    ) -> list[dict[str, Any]]:
        """Recover presentation only for the exact partially delivered native message."""
        if self._framework_targets or history_workspace_id not in (
            source_workspace_id, DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        ):
            return []
        rows = self._read_all(
            """SELECT message.* FROM conversation_messages AS message
               WHERE message.workspace_id=? AND message.actor_id=? AND message.session_id=?
                 AND message.request_id=? AND message.message_id=? AND message.role='assistant'
                 AND (message.workspace_id<>? OR EXISTS (
                   SELECT 1 FROM conversation_native_sessions AS session
                   WHERE session.actor_id=message.actor_id AND session.session_id=message.session_id
                     AND session.source_workspace_id=? AND session.state='open'))
                 AND NOT EXISTS (SELECT 1 FROM conversation_history_quarantine AS quarantine
                   WHERE quarantine.workspace_id=message.workspace_id AND quarantine.actor_id=message.actor_id
                     AND quarantine.session_id=message.session_id AND quarantine.sequence=message.sequence
                     AND quarantine.resolved_at_unix_ms IS NULL)""",
            (history_workspace_id, actor_id, session_id, request_id, f"{request_id}:assistant",
             DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, source_workspace_id),
        )
        if not rows:
            return []
        message, _ = _decode_history_message(rows[0], session_id=session_id)
        return message["attachments"] if message is not None else []

    def _record_message(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        message_id: str,
        request_id: str,
        role: str,
        text: str,
        attachments: list[dict[str, Any]],
        progress: list[dict[str, Any]] | None = None,
        blocks: list[dict[str, Any]] | None = None,
        created_at_unix_ms: int | None = None,
        update_existing: bool = False,
        connection: sqlite3.Connection | None = None,
    ) -> None:
        if role not in {"user", "assistant", "system"}:
            raise ValueError("history role is invalid")
        now_ms = created_at_unix_ms or int(time.time() * 1000)
        normalized_text = text.strip()
        title = _bounded_summary(normalized_text, fallback="附件对话")
        preview = _bounded_summary(normalized_text, fallback="附件")
        encoded_attachments = json.dumps(
            attachments,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        encoded_progress = json.dumps(
            progress or [],
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        encoded_blocks = json.dumps(
            blocks or [],
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        own_connection = connection is None
        with self._connect() if own_connection else nullcontext(connection) as connection:
            if own_connection:
                connection.execute("BEGIN IMMEDIATE")
            connection.execute(
                """
                INSERT OR IGNORE INTO conversation_sessions(
                    workspace_id, actor_id, session_id, title, preview,
                    created_at_unix_ms, updated_at_unix_ms
                ) VALUES(?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    workspace_id,
                    actor_id,
                    session_id,
                    title,
                    preview,
                    now_ms,
                    now_ms,
                ),
            )
            cursor = connection.execute(
                """
                INSERT OR IGNORE INTO conversation_messages(
                    message_id, workspace_id, actor_id, session_id,
                    request_id, role, text, attachments_json,
                    progress_json, blocks_json, created_at_unix_ms
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    message_id,
                    workspace_id,
                    actor_id,
                    session_id,
                    request_id,
                    role,
                    text,
                    encoded_attachments,
                    encoded_progress,
                    encoded_blocks,
                    now_ms,
                ),
            )
            if cursor.rowcount == 0 and update_existing and role == "assistant":
                updated = connection.execute(
                    """
                    UPDATE conversation_messages
                    SET text = ?, attachments_json = ?, progress_json = ?, blocks_json = ?
                    WHERE message_id = ? AND workspace_id = ? AND actor_id = ?
                      AND session_id = ? AND request_id = ? AND role = 'assistant'
                    """,
                    (text, encoded_attachments, encoded_progress, encoded_blocks,
                     message_id, workspace_id, actor_id, session_id, request_id),
                )
                if updated.rowcount == 1:
                    connection.execute(
                        """
                        UPDATE conversation_sessions SET preview = ?, updated_at_unix_ms = ?
                        WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                          AND last_message_sequence = (
                            SELECT sequence FROM conversation_messages WHERE message_id = ?
                          )
                        """,
                        (preview, now_ms, workspace_id, actor_id, session_id, message_id),
                    )
            elif cursor.rowcount == 1:
                sequence = int(cursor.lastrowid)
                connection.execute(
                    """
                    UPDATE conversation_sessions
                    SET preview = ?, updated_at_unix_ms = ?,
                        last_message_sequence = ?, message_count = message_count + 1
                    WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                    """,
                    (
                        preview,
                        now_ms,
                        sequence,
                        workspace_id,
                        actor_id,
                        session_id,
                    ),
                )
            if own_connection:
                connection.commit()

    def list_sessions(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        cursor: int | None = None,
    ) -> dict[str, Any]:
        parameters: list[Any] = [workspace_id, actor_id]
        cursor_clause = ""
        if cursor is not None:
            cursor_clause = "AND page_sequence < ?"
            parameters.append(cursor)
        rows = self._read_all(
            f"""
            WITH projected_sessions AS (
                SELECT
                    sessions.session_id AS session_id,
                    CASE WHEN EXISTS (
                        SELECT 1 FROM conversation_history_quarantine AS quarantine
                        WHERE quarantine.workspace_id = sessions.workspace_id
                          AND quarantine.actor_id = sessions.actor_id
                          AND quarantine.session_id = sessions.session_id
                          AND quarantine.resolved_at_unix_ms IS NULL
                    ) THEN (
                        SELECT message.text
                        FROM conversation_messages AS message
                        WHERE message.workspace_id = sessions.workspace_id
                          AND message.actor_id = sessions.actor_id
                          AND message.session_id = sessions.session_id
                          AND NOT EXISTS (
                              SELECT 1
                              FROM conversation_history_quarantine AS quarantine
                              WHERE quarantine.workspace_id = message.workspace_id
                                AND quarantine.actor_id = message.actor_id
                                AND quarantine.session_id = message.session_id
                                AND quarantine.sequence = message.sequence
                                AND quarantine.resolved_at_unix_ms IS NULL
                          )
                        ORDER BY message.sequence ASC
                        LIMIT 1
                    ) ELSE sessions.title END AS title_source,
                    CASE WHEN EXISTS (
                        SELECT 1 FROM conversation_history_quarantine AS quarantine
                        WHERE quarantine.workspace_id = sessions.workspace_id
                          AND quarantine.actor_id = sessions.actor_id
                          AND quarantine.session_id = sessions.session_id
                          AND quarantine.resolved_at_unix_ms IS NULL
                    ) THEN (
                        SELECT message.text
                        FROM conversation_messages AS message
                        WHERE message.workspace_id = sessions.workspace_id
                          AND message.actor_id = sessions.actor_id
                          AND message.session_id = sessions.session_id
                          AND NOT EXISTS (
                              SELECT 1
                              FROM conversation_history_quarantine AS quarantine
                              WHERE quarantine.workspace_id = message.workspace_id
                                AND quarantine.actor_id = message.actor_id
                                AND quarantine.session_id = message.session_id
                                AND quarantine.sequence = message.sequence
                                AND quarantine.resolved_at_unix_ms IS NULL
                          )
                        ORDER BY message.sequence DESC
                        LIMIT 1
                    ) ELSE sessions.preview END AS preview_source,
                    CASE WHEN EXISTS (
                        SELECT 1 FROM conversation_history_quarantine AS quarantine
                        WHERE quarantine.workspace_id = sessions.workspace_id
                          AND quarantine.actor_id = sessions.actor_id
                          AND quarantine.session_id = sessions.session_id
                          AND quarantine.resolved_at_unix_ms IS NULL
                    ) THEN COALESCE((
                        SELECT message.created_at_unix_ms
                        FROM conversation_messages AS message
                        WHERE message.workspace_id = sessions.workspace_id
                          AND message.actor_id = sessions.actor_id
                          AND message.session_id = sessions.session_id
                          AND NOT EXISTS (
                              SELECT 1
                              FROM conversation_history_quarantine AS quarantine
                              WHERE quarantine.workspace_id = message.workspace_id
                                AND quarantine.actor_id = message.actor_id
                                AND quarantine.session_id = message.session_id
                                AND quarantine.sequence = message.sequence
                                AND quarantine.resolved_at_unix_ms IS NULL
                          )
                        ORDER BY message.sequence DESC
                        LIMIT 1
                    ), sessions.updated_at_unix_ms)
                    ELSE sessions.updated_at_unix_ms END AS visible_updated_at,
                    CASE WHEN EXISTS (
                        SELECT 1 FROM conversation_history_quarantine AS quarantine
                        WHERE quarantine.workspace_id = sessions.workspace_id
                          AND quarantine.actor_id = sessions.actor_id
                          AND quarantine.session_id = sessions.session_id
                          AND quarantine.resolved_at_unix_ms IS NULL
                    ) THEN (
                        SELECT COUNT(*)
                        FROM conversation_messages AS message
                        WHERE message.workspace_id = sessions.workspace_id
                          AND message.actor_id = sessions.actor_id
                          AND message.session_id = sessions.session_id
                          AND NOT EXISTS (
                              SELECT 1
                              FROM conversation_history_quarantine AS quarantine
                              WHERE quarantine.workspace_id = message.workspace_id
                                AND quarantine.actor_id = message.actor_id
                                AND quarantine.session_id = message.session_id
                                AND quarantine.sequence = message.sequence
                                AND quarantine.resolved_at_unix_ms IS NULL
                          )
                    ) ELSE sessions.message_count END AS visible_message_count,
                    CASE WHEN EXISTS (
                        SELECT 1 FROM conversation_history_quarantine AS quarantine
                        WHERE quarantine.workspace_id = sessions.workspace_id
                          AND quarantine.actor_id = sessions.actor_id
                          AND quarantine.session_id = sessions.session_id
                          AND quarantine.resolved_at_unix_ms IS NULL
                    ) THEN COALESCE((
                        SELECT MAX(message.sequence)
                        FROM conversation_messages AS message
                        WHERE message.workspace_id = sessions.workspace_id
                          AND message.actor_id = sessions.actor_id
                          AND message.session_id = sessions.session_id
                          AND NOT EXISTS (
                              SELECT 1
                              FROM conversation_history_quarantine AS quarantine
                              WHERE quarantine.workspace_id = message.workspace_id
                                AND quarantine.actor_id = message.actor_id
                                AND quarantine.session_id = message.session_id
                                AND quarantine.sequence = message.sequence
                                AND quarantine.resolved_at_unix_ms IS NULL
                          )
                    ), sessions.last_message_sequence)
                    ELSE sessions.last_message_sequence END AS page_sequence
                FROM conversation_sessions AS sessions
                WHERE sessions.workspace_id = ? AND sessions.actor_id = ?
            )
            SELECT session_id, title_source, preview_source,
                   visible_updated_at, visible_message_count,
                   page_sequence
            FROM projected_sessions
            WHERE page_sequence IS NOT NULL
              AND page_sequence > 0
              {cursor_clause}
            ORDER BY page_sequence DESC
            LIMIT ?
            """,
            (*parameters, HISTORY_PAGE_SIZE + 1),
        )
        try:
            page = rows[:HISTORY_PAGE_SIZE]
            sessions = [_decode_history_session(row) for row in page]
            next_cursor = (
                _history_session_sequence(page[-1])
                if len(rows) > HISTORY_PAGE_SIZE
                else None
            )
            return {"sessions": sessions, "next_cursor": next_cursor}
        except (IndexError, KeyError, TypeError, ValueError, OverflowError) as exc:
            raise ConversationHistoryStoreError(
                CONVERSATION_HISTORY_CORRUPT,
                retryable=False,
                requires_repair=True,
            ) from exc

    def list_messages(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        cursor: int | None = None,
        legacy_actor_id: str | None = None,
        max_payload_bytes: int | None = None,
    ) -> dict[str, Any]:
        scopes = [(actor_id, session_id)]
        if legacy_actor_id is not None:
            if not self._framework_targets or actor_id != session_id or not _valid_history_identifier(legacy_actor_id):
                raise ValueError("framework history alias is invalid")
            if legacy_actor_id != actor_id:
                scopes.append((legacy_actor_id, legacy_actor_id))
        for scoped_actor, scoped_session in scopes:
            self._reconcile_session_quarantine_once(
                workspace_id=workspace_id,
                actor_id=scoped_actor,
                session_id=scoped_session,
            )
        scan_cursor = cursor
        messages_descending: list[tuple[int, dict[str, Any]]] = []
        evidence: dict[tuple[str, str], list[_QuarantineEvidence]] = {}
        next_cursor: int | None = None
        payload_bytes = 0
        while next_cursor is None:
            rows = self._read_message_rows(
                workspace_id=workspace_id,
                actor_id=actor_id,
                session_id=session_id,
                cursor=scan_cursor,
                limit=HISTORY_PAGE_SIZE + 1,
                legacy_actor_id=legacy_actor_id,
            )
            if not rows:
                break
            for row in rows:
                sequence = _history_row_sequence(row)
                scan_cursor = sequence
                message, row_evidence = _decode_history_message(
                    row,
                    session_id=row["session_id"],
                )
                if row_evidence:
                    evidence.setdefault((row["actor_id"], row["session_id"]), []).extend(row_evidence)
                if message is None:
                    continue
                message_bytes = len(json.dumps(message, ensure_ascii=False).encode("utf-8"))
                if len(messages_descending) == HISTORY_PAGE_SIZE or (
                    max_payload_bytes is not None and messages_descending
                    and payload_bytes + message_bytes > max_payload_bytes
                ):
                    next_cursor = messages_descending[-1][0]
                    break
                messages_descending.append((sequence, message))
                payload_bytes += message_bytes
            if next_cursor is not None or len(rows) < HISTORY_PAGE_SIZE + 1:
                break
        for (scoped_actor, scoped_session), scoped_evidence in evidence.items():
            self._record_quarantine(
                workspace_id=workspace_id,
                actor_id=scoped_actor,
                session_id=scoped_session,
                evidence=scoped_evidence,
            )
        return {
            "messages": [
                message for _, message in reversed(messages_descending)
            ],
            "next_cursor": next_cursor,
        }

    def _read_message_rows(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        cursor: int | None,
        limit: int,
        legacy_actor_id: str | None = None,
    ) -> list[sqlite3.Row]:
        parameters: list[Any] = [workspace_id, actor_id, session_id]
        scope_clause = "message.actor_id = ? AND message.session_id = ?"
        if legacy_actor_id is not None and legacy_actor_id != actor_id:
            scope_clause = f"(({scope_clause}) OR (message.actor_id = ? AND message.session_id = ?))"
            parameters.extend((legacy_actor_id, legacy_actor_id))
        cursor_clause = ""
        if cursor is not None:
            cursor_clause = "AND message.sequence < ?"
            parameters.append(cursor)
        return self._read_all(
            f"""
            SELECT message.sequence, message.message_id, message.request_id,
                   message.role, message.text, message.attachments_json,
                   message.progress_json, message.blocks_json,
                   message.created_at_unix_ms, message.actor_id, message.session_id
            FROM conversation_messages AS message
            WHERE message.workspace_id = ?
              AND {scope_clause}
              {cursor_clause}
              AND NOT EXISTS (
                  SELECT 1
                  FROM conversation_history_quarantine AS quarantine
                  WHERE quarantine.workspace_id = message.workspace_id
                    AND quarantine.actor_id = message.actor_id
                    AND quarantine.session_id = message.session_id
                    AND quarantine.sequence = message.sequence
                    AND quarantine.resolved_at_unix_ms IS NULL
              )
            ORDER BY message.sequence DESC
            LIMIT ?
            """,
            (*parameters, limit),
        )

    def _reconcile_session_quarantine_once(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
    ) -> None:
        key = (workspace_id, actor_id, session_id)
        with self._quarantine_reconcile_lock:
            if key in self._reconciled_sessions:
                return
            self._reconcile_active_quarantine(
                workspace_id=workspace_id,
                actor_id=actor_id,
                session_id=session_id,
                limit=_QUARANTINE_RECONCILE_LIMIT,
            )
            self._reconciled_sessions.add(key)

    def _reconcile_active_quarantine(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        limit: int,
    ) -> None:
        rows = self._read_all(
            """
            WITH active_sequences AS (
                SELECT quarantine.workspace_id, quarantine.actor_id,
                       quarantine.session_id, quarantine.sequence,
                       MIN(COALESCE(
                           quarantine.last_validated_at_unix_ms, 0
                       )) AS validation_order,
                       MIN(quarantine.first_observed_at_unix_ms) AS observed_order
                FROM conversation_history_quarantine AS quarantine
                WHERE quarantine.resolved_at_unix_ms IS NULL
                  AND quarantine.workspace_id = ?
                  AND quarantine.actor_id = ?
                  AND quarantine.session_id = ?
                GROUP BY quarantine.workspace_id, quarantine.actor_id,
                         quarantine.session_id, quarantine.sequence
                ORDER BY validation_order ASC, observed_order ASC
                LIMIT ?
            )
            SELECT active.workspace_id AS quarantine_workspace_id,
                   active.actor_id AS quarantine_actor_id,
                   active.session_id AS quarantine_session_id,
                   active.sequence AS quarantine_sequence,
                   message.sequence AS sequence,
                   message.message_id AS message_id,
                   message.request_id AS request_id,
                   message.role AS role,
                   message.text AS text,
                   message.attachments_json AS attachments_json,
                   message.progress_json AS progress_json,
                   message.blocks_json AS blocks_json,
                   message.created_at_unix_ms AS created_at_unix_ms
            FROM active_sequences AS active
            LEFT JOIN conversation_messages AS message
              ON message.workspace_id = active.workspace_id
             AND message.actor_id = active.actor_id
             AND message.session_id = active.session_id
             AND message.sequence = active.sequence
            ORDER BY active.validation_order ASC, active.sequence ASC
            """,
            (workspace_id, actor_id, session_id, limit),
        )
        if not rows:
            return

        observed_at_unix_ms = int(time.time() * 1000)
        resolutions: list[tuple[int, str, str, str, int, str]] = []
        active: list[tuple[int, str, str, str, int]] = []
        evidence_by_scope: dict[
            tuple[str, str, str],
            list[_QuarantineEvidence],
        ] = {}
        for row in rows:
            quarantine_workspace_id = row["quarantine_workspace_id"]
            quarantine_actor_id = row["quarantine_actor_id"]
            quarantine_session_id = row["quarantine_session_id"]
            quarantine_sequence = row["quarantine_sequence"]
            if (
                not _valid_history_identifier(quarantine_workspace_id)
                or not _valid_history_identifier(quarantine_actor_id)
                or not _valid_history_identifier(quarantine_session_id)
                or not isinstance(quarantine_sequence, int)
                or isinstance(quarantine_sequence, bool)
                or not (0 < quarantine_sequence < 2**64)
            ):
                raise ConversationHistoryStoreError(
                    CONVERSATION_HISTORY_CORRUPT,
                    retryable=False,
                    requires_repair=True,
                )
            reconciliation_key = (
                observed_at_unix_ms,
                quarantine_workspace_id,
                quarantine_actor_id,
                quarantine_session_id,
                quarantine_sequence,
            )
            if row["sequence"] is None:
                resolutions.append((*reconciliation_key, "source_deleted"))
                continue
            message, evidence = _decode_history_message(
                row,
                session_id=quarantine_session_id,
            )
            if message is not None:
                resolutions.append((*reconciliation_key, "record_valid"))
                continue
            active.append(reconciliation_key)
            evidence_by_scope.setdefault(
                (
                    quarantine_workspace_id,
                    quarantine_actor_id,
                    quarantine_session_id,
                ),
                [],
            ).extend(evidence)

        for (
            evidence_workspace_id,
            evidence_actor_id,
            evidence_session_id,
        ), evidence in evidence_by_scope.items():
            self._record_quarantine(
                workspace_id=evidence_workspace_id,
                actor_id=evidence_actor_id,
                session_id=evidence_session_id,
                evidence=evidence,
            )
        self._record_quarantine_reconciliation(
            resolutions=resolutions,
            active=active,
        )

    def _record_quarantine_reconciliation(
        self,
        *,
        resolutions: list[tuple[int, str, str, str, int, str]],
        active: list[tuple[int, str, str, str, int]],
    ) -> None:
        if not resolutions and not active:
            return
        try:
            with self._connect() as connection:
                if resolutions:
                    connection.executemany(
                        """
                        UPDATE conversation_history_quarantine
                        SET last_validated_at_unix_ms = ?,
                            resolved_at_unix_ms = ?, resolution = ?
                        WHERE workspace_id = ? AND actor_id = ?
                          AND session_id = ? AND sequence = ?
                          AND resolved_at_unix_ms IS NULL
                        """,
                        [
                            (
                                observed_at_unix_ms,
                                observed_at_unix_ms,
                                resolution,
                                resolved_workspace_id,
                                resolved_actor_id,
                                resolved_session_id,
                                resolved_sequence,
                            )
                            for (
                                observed_at_unix_ms,
                                resolved_workspace_id,
                                resolved_actor_id,
                                resolved_session_id,
                                resolved_sequence,
                                resolution,
                            ) in resolutions
                        ],
                    )
                if active:
                    connection.executemany(
                        """
                        UPDATE conversation_history_quarantine
                        SET last_validated_at_unix_ms = ?
                        WHERE workspace_id = ? AND actor_id = ?
                          AND session_id = ? AND sequence = ?
                          AND resolved_at_unix_ms IS NULL
                        """,
                        active,
                    )
                deleted_scopes = {
                    (
                        resolved_workspace_id,
                        resolved_actor_id,
                        resolved_session_id,
                    )
                    for (
                        _observed_at_unix_ms,
                        resolved_workspace_id,
                        resolved_actor_id,
                        resolved_session_id,
                        _resolved_sequence,
                        resolution,
                    ) in resolutions
                    if resolution == "source_deleted"
                }
                for deleted_workspace_id, deleted_actor_id, deleted_session_id in (
                    deleted_scopes
                ):
                    scope = (
                        deleted_workspace_id,
                        deleted_actor_id,
                        deleted_session_id,
                    )
                    count_row = connection.execute(
                        """
                        SELECT COUNT(*) AS message_count
                        FROM conversation_messages
                        WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                        """,
                        scope,
                    ).fetchone()
                    message_count = int(count_row["message_count"])
                    if message_count == 0:
                        connection.execute(
                            """
                            DELETE FROM conversation_sessions
                            WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                            """,
                            scope,
                        )
                        continue
                    first_row = connection.execute(
                        """
                        SELECT sequence, text, created_at_unix_ms
                        FROM conversation_messages
                        WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                        ORDER BY sequence ASC
                        LIMIT 1
                        """,
                        scope,
                    ).fetchone()
                    last_row = connection.execute(
                        """
                        SELECT sequence, text, created_at_unix_ms
                        FROM conversation_messages
                        WHERE workspace_id = ? AND actor_id = ? AND session_id = ?
                        ORDER BY sequence DESC
                        LIMIT 1
                        """,
                        scope,
                    ).fetchone()
                    if first_row is None or last_row is None:
                        raise ConversationHistoryStoreError(
                            CONVERSATION_HISTORY_CORRUPT,
                            retryable=False,
                            requires_repair=True,
                        )
                    _history_row_sequence(first_row)
                    last_sequence = _history_row_sequence(last_row)
                    first_created_at = first_row["created_at_unix_ms"]
                    last_created_at = last_row["created_at_unix_ms"]
                    if (
                        not isinstance(first_created_at, int)
                        or isinstance(first_created_at, bool)
                        or not (0 <= first_created_at < 2**64)
                        or not isinstance(last_created_at, int)
                        or isinstance(last_created_at, bool)
                        or not (0 <= last_created_at < 2**64)
                    ):
                        raise ConversationHistoryStoreError(
                            CONVERSATION_HISTORY_CORRUPT,
                            retryable=False,
                            requires_repair=True,
                        )
                    first_text = first_row["text"]
                    last_text = last_row["text"]
                    title = _bounded_summary(
                        first_text if _valid_utf8_text(first_text) else "",
                        fallback="附件对话",
                    )
                    preview = _bounded_summary(
                        last_text if _valid_utf8_text(last_text) else "",
                        fallback="附件",
                    )
                    connection.execute(
                        """
                        INSERT INTO conversation_sessions(
                            workspace_id, actor_id, session_id, title, preview,
                            created_at_unix_ms, updated_at_unix_ms,
                            last_message_sequence, message_count
                        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
                        ON CONFLICT(workspace_id, actor_id, session_id) DO UPDATE SET
                            title = excluded.title,
                            preview = excluded.preview,
                            created_at_unix_ms = excluded.created_at_unix_ms,
                            updated_at_unix_ms = excluded.updated_at_unix_ms,
                            last_message_sequence = excluded.last_message_sequence,
                            message_count = excluded.message_count
                        """,
                        (
                            *scope,
                            title,
                            preview,
                            first_created_at,
                            last_created_at,
                            last_sequence,
                            message_count,
                        ),
                    )
                connection.commit()
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="quarantine") from exc

    def _connect(self) -> sqlite3.Connection:
        connection: sqlite3.Connection | None = None
        try:
            connection = sqlite3.connect(self._path, timeout=1)
            connection.row_factory = sqlite3.Row
            connection.execute("PRAGMA foreign_keys = ON")
            connection.execute("PRAGMA busy_timeout = 10000")
            return connection
        except (sqlite3.Error, UnicodeError) as exc:
            if connection is not None:
                connection.close()
            raise _sqlite_store_error(exc, operation="connect") from exc

    def _read_all(self, sql: str, parameters: tuple[Any, ...]) -> list[sqlite3.Row]:
        try:
            with self._connect() as connection:
                return list(connection.execute(sql, parameters).fetchall())
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="read") from exc

    def _record_quarantine(
        self,
        *,
        workspace_id: str,
        actor_id: str,
        session_id: str,
        evidence: list[_QuarantineEvidence],
    ) -> None:
        observed_at_unix_ms = int(time.time() * 1000)
        try:
            with self._connect() as connection:
                connection.executemany(
                    """
                    INSERT INTO conversation_history_quarantine(
                        workspace_id, actor_id, session_id, sequence,
                        message_id, field_name, reason_code, payload_sha256,
                        payload_size_bytes, exception_type,
                        first_observed_at_unix_ms, last_validated_at_unix_ms
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(
                        workspace_id, actor_id, session_id, sequence,
                        field_name, payload_sha256
                    ) DO UPDATE SET
                        message_id = excluded.message_id,
                        reason_code = excluded.reason_code,
                        payload_size_bytes = excluded.payload_size_bytes,
                        exception_type = excluded.exception_type,
                        last_validated_at_unix_ms = excluded.last_validated_at_unix_ms,
                        resolved_at_unix_ms = NULL,
                        resolution = NULL
                    """,
                    [
                        (
                            workspace_id,
                            actor_id,
                            session_id,
                            item.sequence,
                            item.message_id,
                            item.field_name,
                            _RECORD_CODEC_CORRUPT,
                            item.payload_sha256,
                            item.payload_size_bytes,
                            item.exception_type,
                            observed_at_unix_ms,
                            observed_at_unix_ms,
                        )
                        for item in evidence
                    ],
                )
                connection.commit()
        except ConversationHistoryStoreError:
            raise
        except (sqlite3.Error, UnicodeError) as exc:
            raise _sqlite_store_error(exc, operation="quarantine") from exc


def _valid_native_session_identifier(value: object) -> bool:
    return isinstance(value, str) and _NATIVE_SESSION_IDENTIFIER.fullmatch(value) is not None


def _canonical_native_session_mutation(
    source_workspace_id: str, operation: str, request: dict[str, Any],
) -> dict[str, Any]:
    fields = {
        "create": {"mutation_id", "target", "title"},
        "rename": {"mutation_id", "session", "expected_revision", "title"},
        "close": {"mutation_id", "session", "expected_revision"},
    }.get(operation)
    if fields is None or not isinstance(request, dict) or request.keys() != fields:
        raise ValueError(_SESSION_INVALID)
    mutation_id = request["mutation_id"]
    if not isinstance(mutation_id, str) or not _NATIVE_MUTATION_ID.fullmatch(mutation_id):
        raise ValueError(_SESSION_INVALID)
    canonical = {**request, "operation": operation}
    if "title" in request:
        title = request["title"]
        if not _valid_utf8_text(title) or "\0" in title:
            raise ValueError(_SESSION_INVALID)
        title = title.strip(_NATIVE_TITLE_TRIM)
        if not 1 <= len(title) <= 128:
            raise ValueError(_SESSION_INVALID)
        canonical["title"] = title
    if operation == "create":
        if request["target"] != {"kind": "beichen"}:
            raise ValueError(_SESSION_INVALID)
    else:
        session = request["session"]
        revision = request["expected_revision"]
        if (not isinstance(session, dict)
            or session.keys() != {"authority", "source_workspace_id", "conversation_id"}
            or not _valid_native_session_identifier(session["conversation_id"])
            or type(revision) is not int or not 1 <= revision < (1 << 63)):
            raise ValueError(_SESSION_INVALID)
        if session["authority"] != "native" or session["source_workspace_id"] != source_workspace_id:
            raise ValueError(_SESSION_DENIED)
    return canonical


def _native_session_summary(row: sqlite3.Row) -> dict[str, Any]:
    is_open = row["state"] == "open"
    return {
        "session": {
            "authority": "native", "source_workspace_id": row["source_workspace_id"],
            "conversation_id": row["session_id"],
        },
        "target": {"kind": "beichen"},
        "title": row["title"],
        "state": row["state"],
        "revision": row["revision"],
        "created_at_unix_ms": row["created_at_unix_ms"],
        "updated_at_unix_ms": row["updated_at_unix_ms"],
        "capabilities": {"send": is_open, "rename": is_open, "close": is_open},
    }


def _decode_history_message(
    row: sqlite3.Row,
    *,
    session_id: str,
) -> tuple[dict[str, Any] | None, list[_QuarantineEvidence]]:
    try:
        _history_row_sequence(row)
        message_id = row["message_id"]
        request_id = row["request_id"]
        role = row["role"]
        text = row["text"]
        raw_created_at_unix_ms = row["created_at_unix_ms"]
        if not isinstance(raw_created_at_unix_ms, int) or isinstance(
            raw_created_at_unix_ms,
            bool,
        ):
            raise TypeError("history timestamp is not an integer")
        created_at_unix_ms = raw_created_at_unix_ms
        if (
            not _valid_history_identifier(message_id)
            or not _valid_history_identifier(request_id)
            or not _valid_history_identifier(session_id)
            or role not in {"user", "assistant", "system"}
            or not isinstance(text, str)
            or len(text.encode("utf-8")) > _MAX_MESSAGE_BYTES
            or not (0 <= created_at_unix_ms < 2**64)
        ):
            raise ValueError("history row identity is invalid")
    except (IndexError, KeyError, TypeError, UnicodeError, ValueError, OverflowError) as exc:
        evidence = _quarantine_evidence(
            row,
            field_name="record",
            raw_value=_history_row_evidence_payload(row),
            exception=exc,
        )
        return None, [evidence]

    evidence: list[_QuarantineEvidence] = []
    decoded_fields: dict[str, list[dict[str, Any]]] = {}
    for response_field, database_field in (
        ("attachments", "attachments_json"),
        ("progress", "progress_json"),
        ("blocks", "blocks_json"),
    ):
        raw_value = row[database_field]
        decoded: object = None
        try:
            if not isinstance(raw_value, str):
                raise TypeError("history JSON field is not text")
            decoded = json.loads(
                raw_value,
                object_pairs_hook=_strict_json_object,
                parse_constant=_reject_json_constant,
            )
            if not isinstance(decoded, list) or not all(
                isinstance(item, dict) for item in decoded
            ):
                raise ValueError("history JSON field is not an object list")
            _validate_history_wire_field(response_field, decoded)
        except (RecursionError, TypeError, ValueError) as exc:
            evidence.append(
                _quarantine_evidence(
                    row,
                    field_name=database_field,
                    raw_value=raw_value,
                    exception=exc,
                )
            )
            continue
        decoded_fields[response_field] = decoded

    if evidence:
        return None, evidence

    return (
        {
            "message_id": message_id,
            "request_id": request_id,
            "session_id": session_id,
            "role": role,
            "text": text,
            **decoded_fields,
            "created_at_unix_ms": created_at_unix_ms,
        },
        evidence,
    )


def _history_row_sequence(row: sqlite3.Row) -> int:
    try:
        sequence = int(row["sequence"])
    except (IndexError, KeyError, TypeError, ValueError, OverflowError) as exc:
        raise ConversationHistoryStoreError(
            CONVERSATION_HISTORY_CORRUPT,
            retryable=False,
            requires_repair=True,
        ) from exc
    if not (0 < sequence < 2**64):
        raise ConversationHistoryStoreError(
            CONVERSATION_HISTORY_CORRUPT,
            retryable=False,
            requires_repair=True,
        )
    return sequence


def _decode_history_session(row: sqlite3.Row) -> dict[str, Any]:
    session_id = row["session_id"]
    title_source = row["title_source"]
    preview_source = row["preview_source"]
    updated_at_unix_ms = row["visible_updated_at"]
    message_count = row["visible_message_count"]
    placeholder = message_count == 0
    if (
        not _valid_history_identifier(session_id)
        or (
            not placeholder
            and (
                not _valid_utf8_text(title_source)
                or not _valid_utf8_text(preview_source)
            )
        )
        or not isinstance(updated_at_unix_ms, int)
        or isinstance(updated_at_unix_ms, bool)
        or not (0 <= updated_at_unix_ms < 2**64)
        or not isinstance(message_count, int)
        or isinstance(message_count, bool)
        or not (0 <= message_count < 2**64)
    ):
        raise ValueError("history session projection is invalid")
    return {
        "session_id": session_id,
        "title": (
            "对话记录待修复"
            if placeholder
            else _bounded_summary(title_source, fallback="附件对话")
        ),
        "preview": (
            "记录已安全隔离"
            if placeholder
            else _bounded_summary(preview_source, fallback="附件")
        ),
        "updated_at_unix_ms": updated_at_unix_ms,
        "message_count": message_count,
    }


def _history_session_sequence(row: sqlite3.Row) -> int:
    sequence = row["page_sequence"]
    if (
        not isinstance(sequence, int)
        or isinstance(sequence, bool)
        or not (0 < sequence < 2**64)
    ):
        raise ValueError("history session sequence is invalid")
    return sequence


def _validate_history_wire_field(
    field_name: str,
    value: list[dict[str, Any]],
) -> None:
    if field_name == "attachments":
        if len(value) > _MAX_ATTACHMENTS or any(
            not _valid_history_attachment(item) for item in value
        ):
            raise ValueError("history attachments are invalid")
        return
    if field_name == "progress":
        if any(not _valid_history_progress(item) for item in value):
            raise ValueError("history progress is invalid")
        return
    if field_name == "blocks" and any(
        not _valid_history_block(item) for item in value
    ):
        raise ValueError("history blocks are invalid")


def _valid_history_attachment(value: dict[str, Any]) -> bool:
    mime_type = value.get("mime_type")
    size_bytes = value.get("size_bytes")
    display_name = value.get("display_name")
    return (
        _valid_history_identifier(value.get("attachment_id"))
        and _valid_utf8_text(display_name)
        and bool(display_name.strip())
        and len(display_name) <= 255
        and value.get("media_kind") in _MEDIA_KINDS
        and (mime_type is None or _valid_utf8_text(mime_type))
        and isinstance(size_bytes, int)
        and not isinstance(size_bytes, bool)
        and 0 <= size_bytes <= _MAX_ATTACHMENT_BYTES
    )


def _valid_history_progress(value: dict[str, Any]) -> bool:
    label = value.get("label")
    detail = value.get("detail")
    subagent_task = value.get("subagent_task")
    return (
        _valid_history_identifier(value.get("item_id"))
        and value.get("kind") in _PROGRESS_KINDS
        and value.get("state") in _PROGRESS_STATES
        and _valid_utf8_text(label)
        and bool(label.strip())
        and len(label) <= 256
        and (detail is None or _valid_utf8_text(detail) and len(detail) <= 1_024)
        and (
            subagent_task is None
            or _valid_utf8_text(subagent_task)
            and len(subagent_task) <= 4_096
        )
    )


def _valid_history_block(value: dict[str, Any]) -> bool:
    kind = value.get("kind")
    if kind == "attachment":
        return _valid_history_identifier(value.get("attachment_id"))
    if kind == "text":
        text = value.get("text")
        return isinstance(text, str) and len(text.encode("utf-8")) <= _MAX_MESSAGE_BYTES
    if kind == "progress":
        progress = value.get("progress")
        return isinstance(progress, dict) and _valid_history_progress(progress)
    return False


def _valid_history_identifier(value: object) -> bool:
    return (
        isinstance(value, str)
        and 0 < len(value) <= _MAX_IDENTIFIER_LENGTH
        and value.isascii()
        and not any(character.isspace() for character in value)
    )


def _valid_utf8_text(value: object) -> bool:
    if not isinstance(value, str):
        return False
    try:
        value.encode("utf-8")
    except UnicodeError:
        return False
    return True


def _quarantine_evidence(
    row: sqlite3.Row,
    *,
    field_name: str,
    raw_value: object,
    exception: BaseException,
) -> _QuarantineEvidence:
    try:
        sequence = int(row["sequence"])
    except (IndexError, KeyError, TypeError, ValueError, OverflowError):
        sequence = 0
    try:
        raw_message_id = row["message_id"]
    except (IndexError, KeyError):
        raw_message_id = None
    message_id = (
        raw_message_id if _valid_history_identifier(raw_message_id) else None
    )
    payload = _evidence_payload(raw_value)
    return _QuarantineEvidence(
        sequence=sequence,
        message_id=message_id,
        field_name=field_name,
        payload_sha256=hashlib.sha256(payload).hexdigest(),
        payload_size_bytes=len(payload),
        exception_type=type(exception).__name__,
    )


def _history_row_evidence_payload(row: sqlite3.Row) -> tuple[object, ...]:
    values: list[object] = []
    for field in (
        "sequence",
        "message_id",
        "request_id",
        "role",
        "text",
        "created_at_unix_ms",
    ):
        try:
            values.append(row[field])
        except (IndexError, KeyError, TypeError):
            values.append("<unreadable>")
    return tuple(values)


def _evidence_payload(value: object) -> bytes:
    if isinstance(value, str):
        return value.encode("utf-8", errors="surrogatepass")
    if isinstance(value, bytes):
        return value
    return repr(value).encode("utf-8", errors="backslashreplace")


def _strict_json_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    value: dict[str, object] = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate JSON key")
        value[key] = item
    return value


def _reject_json_constant(_value: str) -> object:
    raise ValueError("non-finite JSON number")


def _sqlite_store_error(
    error: sqlite3.Error | UnicodeError,
    *,
    operation: str,
) -> ConversationHistoryStoreError:
    raw_code = getattr(error, "sqlite_errorcode", None)
    base_code = raw_code & 0xFF if isinstance(raw_code, int) else None
    transient = base_code in _TRANSIENT_SQLITE_CODES
    corruption = (
        isinstance(error, UnicodeError)
        or base_code in _CORRUPT_SQLITE_CODES
        or (not transient and operation in {"initialize", "connect", "read"})
    )
    result = ConversationHistoryStoreError(
        CONVERSATION_HISTORY_CORRUPT if corruption else CONVERSATION_HISTORY_UNAVAILABLE,
        retryable=not corruption,
        requires_repair=corruption,
    )
    if operation in {"write", "quarantine"}:
        result.beichen_failure_stage = f"runtime.conversation_history.{operation}"
    return result


def history_attachment(value: Any) -> dict[str, Any]:
    if hasattr(value, "model_dump"):
        value = value.model_dump(mode="json")
    if not isinstance(value, dict):
        return {}
    media_kind = value.get("media_kind") or value.get("media_type") or "file"
    display_name = value.get("display_name") or value.get("filename") or "附件"
    return {
        "attachment_id": str(value.get("attachment_id") or "attachment"),
        "display_name": str(display_name),
        "media_kind": str(media_kind),
        "mime_type": value.get("mime_type"),
        "size_bytes": int(value.get("size_bytes") or 0),
    }


def history_progress(
    value: Any,
    *,
    fallback_item_id: str,
) -> dict[str, Any] | None:
    if not isinstance(value, dict):
        return None
    label = value.get("text")
    if not isinstance(label, str) or not label.strip():
        return None
    phase = str(value.get("phase") or "status")
    kind = phase if phase in {"thinking", "tool_call", "tool_result"} else "status"
    status = str(value.get("status") or "progress")
    state = (
        "completed"
        if status in {"success", "notice"}
        else "failed"
        if status in {"warning", "error"}
        else "running"
    )
    explicit_item_id = value.get("item_id")
    tool_call_id = value.get("tool_call_id")
    item_id = (
        str(explicit_item_id)
        if isinstance(explicit_item_id, str) and explicit_item_id
        else (
            str(tool_call_id)
            if isinstance(tool_call_id, str) and tool_call_id
            else fallback_item_id
        )
    )
    tool_name = value.get("tool_name")
    subagent_task = value.get("subagent_task")
    return {
        "item_id": item_id,
        "kind": kind,
        "state": state,
        "label": label.strip()[:256],
        "detail": (
            str(tool_name)[:1024]
            if isinstance(tool_name, str) and tool_name
            else None
        ),
        "subagent_task": (
            str(subagent_task)[:4096]
            if isinstance(subagent_task, str) and subagent_task.strip()
            else None
        ),
    }


def _bounded_summary(value: str, *, fallback: str) -> str:
    normalized = " ".join(value.split())
    if not normalized:
        return fallback
    return normalized if len(normalized) <= 72 else normalized[:71].rstrip() + "…"
