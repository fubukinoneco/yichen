from __future__ import annotations

import json
import sqlite3
import threading
import time
from functools import wraps
from pathlib import Path
from typing import Any, Literal
from uuid import uuid4

from ..contracts import ContextFragment, ContextQuery
from ..xingshi_graph.sqlite_database import sqlite_file_uri


COGNITION_RECOVERY_CACHE_CONTRACT = "beichen.cognition-recovery-cache.v1"
COGNITION_RECOVERY_CACHE_STATUS_OPERATION = (
    "beichen.recovery.cognition_cache.status"
)
COGNITION_RECOVERY_CACHE_ARM_OPERATION = "beichen.recovery.cognition_cache.arm"
COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION = (
    "beichen.recovery.cognition_cache.begin_drain"
)
COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION = (
    "beichen.recovery.cognition_cache.confirm_close"
)
COGNITION_RECOVERY_CACHE_CONFIRM_REPLAY_OPERATION = (
    "beichen.recovery.cognition_cache.confirm_replay"
)

FORMAL_QUARANTINE_TRIGGER = "formal_quarantined"
MANUAL_REPAIR_TRIGGER = "manual_repair"
_VALID_TRIGGERS = frozenset({FORMAL_QUARANTINE_TRIGGER, MANUAL_REPAIR_TRIGGER})
_VALID_STATES = frozenset({"inactive", "active", "draining"})
_MAX_ID_BYTES = 256
_MAX_TEXT_BYTES = 64 * 1024
_MAX_ATTACHMENTS_BYTES = 64 * 1024
_MAX_CONTEXT_BYTES = 16 * 1024
_MAX_CONTEXT_MESSAGES = 24
_MAX_DRAIN_LIMIT = 100


class CognitionRecoveryCacheError(RuntimeError):
    def __init__(self, code: str, *, retryable: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.retryable = retryable


def _translate_storage_errors(method):
    @wraps(method)
    def wrapped(*args, **kwargs):
        try:
            return method(*args, **kwargs)
        except CognitionRecoveryCacheError:
            raise
        except (OSError, sqlite3.Error, UnicodeError) as exc:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_unavailable",
                retryable=True,
            ) from exc

    return wrapped


class CognitionRecoveryCache:
    """Isolated recovery-only dialogue buffer; never a formal memory store."""

    def __init__(self, data_root: Path) -> None:
        state_dir = data_root / "runtime_state" / "beichen_hub" / "recovery"
        state_dir.mkdir(parents=True, exist_ok=True)
        self._path = state_dir / "cognition_recovery_cache.sqlite3"
        self._lock = threading.RLock()
        try:
            with self._connect() as connection:
                connection.executescript(
                    """
                    PRAGMA journal_mode = WAL;
                    CREATE TABLE IF NOT EXISTS cognition_recovery_state (
                        singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                        state TEXT NOT NULL CHECK(
                            state IN ('inactive', 'active', 'draining')
                        ),
                        activation_id TEXT,
                        trigger TEXT,
                        incident_id TEXT,
                        activated_at_unix_ms INTEGER,
                        drain_watermark INTEGER,
                        last_closed_activation_id TEXT,
                        last_closed_watermark INTEGER,
                        last_owner_probe_receipt_id TEXT,
                        closed_at_unix_ms INTEGER
                    );
                    INSERT OR IGNORE INTO cognition_recovery_state(
                        singleton, state
                    ) VALUES(1, 'inactive');
                    CREATE TABLE IF NOT EXISTS cognition_recovery_entries (
                        sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                        activation_id TEXT NOT NULL,
                        message_id TEXT NOT NULL UNIQUE,
                        source_event_id TEXT NOT NULL,
                        source_information_id TEXT NOT NULL UNIQUE,
                        source_revision TEXT NOT NULL,
                        source_final_hash TEXT,
                        experience_order INTEGER,
                        run_id TEXT,
                        request_id TEXT NOT NULL,
                        source_instance_id TEXT NOT NULL,
                        activity_scope TEXT NOT NULL,
                        actor_external_id TEXT NOT NULL,
                        workspace_id TEXT,
                        actor_id TEXT,
                        session_id TEXT,
                        role TEXT NOT NULL CHECK(
                            role IN ('user', 'assistant', 'system')
                        ),
                        text TEXT NOT NULL,
                        attachments_json TEXT NOT NULL,
                        created_at_unix_ms INTEGER NOT NULL,
                        formal_receipt_id TEXT,
                        formal_revision TEXT,
                        formal_readback_hash TEXT,
                        replay_confirmed_at_unix_ms INTEGER
                    );
                    CREATE TABLE IF NOT EXISTS cognition_self_repair_journal (
                        activation_id TEXT NOT NULL,
                        record_key TEXT NOT NULL,
                        payload_json TEXT NOT NULL,
                        updated_at_unix_ms INTEGER NOT NULL,
                        PRIMARY KEY (activation_id, record_key)
                    );
                    """
                )
                state_columns = {
                    str(row["name"])
                    for row in connection.execute(
                        "PRAGMA table_info(cognition_recovery_state)"
                    ).fetchall()
                }
                if "last_owner_probe_receipt_id" not in state_columns:
                    connection.execute(
                        "ALTER TABLE cognition_recovery_state "
                        "ADD COLUMN last_owner_probe_receipt_id TEXT"
                    )
                self._migrate_entry_scope_columns(connection)
                connection.execute(
                    """
                    CREATE INDEX IF NOT EXISTS idx_cognition_recovery_scope_v2
                    ON cognition_recovery_entries(
                        activation_id, source_instance_id, activity_scope,
                        actor_external_id, sequence DESC
                    )
                    """
                )
        except sqlite3.Error as exc:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_unavailable",
                retryable=True,
            ) from exc

    @property
    def path(self) -> Path:
        return self._path

    @_translate_storage_errors
    def status(self) -> dict[str, object]:
        with self._lock, self._connect(read_only=True) as connection:
            state = self._state_row(connection)
            watermark = self._watermark(connection, state["activation_id"])
            entry_count = self._entry_count(connection, state["activation_id"])
            confirmed_count = self._confirmed_entry_count(
                connection, state["activation_id"]
            )
            unlinked_count = self._unlinked_entry_count(
                connection, state["activation_id"]
            )
            confirmed_through = self._confirmed_through_sequence(
                connection, state["activation_id"]
            )
            return self._status_payload(
                state,
                watermark,
                entry_count,
                confirmed_count,
                confirmed_through,
                unlinked_count,
            )

    @_translate_storage_errors
    def is_active(self) -> bool:
        with self._lock, self._connect() as connection:
            return self._state_row(connection)["state"] in {"active", "draining"}

    @_translate_storage_errors
    def self_repair_records(self, activation_id: str) -> dict[str, dict[str, Any]]:
        """Read dispatch/effect evidence, not an alternative work queue."""
        activation_id = _validated_id(activation_id, "activation_id")
        with self._lock, self._connect() as connection:
            rows = connection.execute(
                "SELECT record_key, payload_json FROM cognition_self_repair_journal "
                "WHERE activation_id = ?",
                (activation_id,),
            ).fetchall()
            return {str(row["record_key"]): json.loads(row["payload_json"]) for row in rows}

    @_translate_storage_errors
    def record_self_repair(
        self, activation_id: str, record_key: str, payload: dict[str, Any]
    ) -> None:
        activation_id = _validated_id(activation_id, "activation_id")
        record_key = _validated_id(record_key, "record_key")
        encoded = json.dumps(payload, ensure_ascii=True, separators=(",", ":"))
        with self._lock, self._connect() as connection:
            connection.execute(
                "INSERT INTO cognition_self_repair_journal "
                "(activation_id, record_key, payload_json, updated_at_unix_ms) "
                "VALUES (?, ?, ?, ?) ON CONFLICT(activation_id, record_key) "
                "DO UPDATE SET payload_json = excluded.payload_json, "
                "updated_at_unix_ms = excluded.updated_at_unix_ms",
                (activation_id, record_key, encoded, int(time.time() * 1000)),
            )

    @_translate_storage_errors
    def arm(
        self,
        *,
        trigger: Literal["manual_repair", "formal_quarantined"],
        incident_id: str,
    ) -> dict[str, object]:
        if trigger not in _VALID_TRIGGERS:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_trigger_invalid"
            )
        incident_id = _validated_id(incident_id, "incident_id")
        now = int(time.time() * 1000)
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            state = self._state_row(connection)
            if state["state"] == "inactive":
                activation_id = f"cog-recovery-{uuid4().hex}"
                connection.execute(
                    """
                    UPDATE cognition_recovery_state
                    SET state = 'active', activation_id = ?, trigger = ?,
                        incident_id = ?, activated_at_unix_ms = ?,
                        drain_watermark = NULL
                    WHERE singleton = 1
                    """,
                    (activation_id, trigger, incident_id, now),
                )
                state = self._state_row(connection)
            watermark = self._watermark(connection, state["activation_id"])
            entry_count = self._entry_count(connection, state["activation_id"])
            confirmed_count = self._confirmed_entry_count(
                connection, state["activation_id"]
            )
            unlinked_count = self._unlinked_entry_count(
                connection, state["activation_id"]
            )
            confirmed_through = self._confirmed_through_sequence(
                connection, state["activation_id"]
            )
            return self._status_payload(
                state,
                watermark,
                entry_count,
                confirmed_count,
                confirmed_through,
                unlinked_count,
            )

    @_translate_storage_errors
    def record_message(
        self,
        *,
        source_instance_id: str,
        activity_scope: str,
        actor_external_id: str,
        request_id: str,
        role: Literal["user", "assistant", "system"],
        text: str,
        attachments: list[dict[str, Any]],
        source_event_id: str | None = None,
        source_information_id: str | None = None,
        source_revision: str = "recovery-cache:v1",
        source_final_hash: str | None = None,
        experience_order: int | None = None,
        run_id: str | None = None,
        created_at_unix_ms: int | None = None,
    ) -> bool:
        source_instance_id = _validated_id(
            source_instance_id, "source_instance_id"
        )
        activity_scope = _validated_id(activity_scope, "activity_scope")
        actor_external_id = _validated_id(
            actor_external_id, "actor_external_id"
        )
        request_id = _validated_id(request_id, "request_id")
        source_event_id = _validated_id(
            source_event_id or request_id, "source_event_id"
        )
        source_information_id = _validated_id(
            source_information_id or f"{request_id}:{role}",
            "source_information_id",
        )
        source_revision = _validated_id(source_revision, "source_revision")
        if source_final_hash is not None:
            source_final_hash = _validated_id(
                source_final_hash, "source_final_hash"
            )
        if experience_order is not None and (
            not isinstance(experience_order, int)
            or isinstance(experience_order, bool)
            or experience_order < 1
        ):
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            )
        if run_id is not None:
            run_id = _validated_id(run_id, "run_id")
        if role not in {"user", "assistant", "system"}:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            )
        if not isinstance(text, str) or len(text.encode("utf-8")) > _MAX_TEXT_BYTES:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            )
        try:
            attachments_json = json.dumps(
                attachments,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            )
        except (TypeError, ValueError, UnicodeError) as exc:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            ) from exc
        if len(attachments_json.encode("utf-8")) > _MAX_ATTACHMENTS_BYTES:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            )
        occurred_at = (
            int(time.time() * 1000)
            if created_at_unix_ms is None
            else created_at_unix_ms
        )
        if (
            not isinstance(occurred_at, int)
            or isinstance(occurred_at, bool)
            or occurred_at < 0
        ):
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_invalid"
            )
        message_id = source_information_id
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            state = self._state_row(connection)
            activation_id = state["activation_id"]
            if state["state"] not in {"active", "draining"} or not activation_id:
                return False
            cursor = connection.execute(
                """
                INSERT OR IGNORE INTO cognition_recovery_entries(
                    activation_id, message_id, source_event_id,
                    source_information_id, source_revision, source_final_hash,
                    experience_order, run_id, request_id, source_instance_id,
                    activity_scope, actor_external_id, role, text, attachments_json,
                    created_at_unix_ms, workspace_id, actor_id, session_id
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    activation_id,
                    message_id,
                    source_event_id,
                    source_information_id,
                    source_revision,
                    source_final_hash,
                    experience_order,
                    run_id,
                    request_id,
                    source_instance_id,
                    activity_scope,
                    actor_external_id,
                    role,
                    text,
                    attachments_json,
                    occurred_at,
                    source_instance_id,
                    actor_external_id,
                    activity_scope,
                ),
            )
            if cursor.rowcount == 1:
                return True
            existing = connection.execute(
                """
                SELECT activation_id, message_id, source_event_id,
                       source_information_id, source_revision,
                       source_final_hash, experience_order, run_id, request_id,
                       source_instance_id, activity_scope, actor_external_id,
                       role, text, attachments_json, created_at_unix_ms
                FROM cognition_recovery_entries
                WHERE message_id = ? OR source_information_id = ?
                """,
                (message_id, source_information_id),
            ).fetchone()
            expected = (
                activation_id,
                message_id,
                source_event_id,
                source_information_id,
                source_revision,
                source_final_hash,
                experience_order,
                run_id,
                request_id,
                source_instance_id,
                activity_scope,
                actor_external_id,
                role,
                text,
                attachments_json,
                occurred_at,
            )
            if existing is not None and tuple(existing) == expected:
                return False
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_message_conflict"
            )

    @_translate_storage_errors
    def session_context(
        self,
        *,
        source_instance_id: str,
        activity_scope: str,
        actor_external_id: str,
    ) -> str:
        source_instance_id = _validated_id(
            source_instance_id, "source_instance_id"
        )
        activity_scope = _validated_id(activity_scope, "activity_scope")
        actor_external_id = _validated_id(
            actor_external_id, "actor_external_id"
        )
        with self._lock, self._connect() as connection:
            state = self._state_row(connection)
            activation_id = state["activation_id"]
            if state["state"] not in {"active", "draining"} or not activation_id:
                return ""
            rows = connection.execute(
                """
                SELECT role, text
                FROM cognition_recovery_entries
                WHERE activation_id = ? AND source_instance_id = ?
                  AND activity_scope = ? AND actor_external_id = ?
                ORDER BY sequence DESC
                LIMIT ?
                """,
                (
                    activation_id,
                    source_instance_id,
                    activity_scope,
                    actor_external_id,
                    _MAX_CONTEXT_MESSAGES,
                ),
            ).fetchall()
        lines = [
            _context_role_label(str(row["role"])) + "：" + str(row["text"])
            for row in reversed(rows)
            if str(row["text"]).strip()
        ]
        return _bounded_tail("\n".join(lines), _MAX_CONTEXT_BYTES)

    @_translate_storage_errors
    def session_context_for_query(
        self,
        *,
        source_instance_id: str,
        activity_scope: str,
        actor_external_id: str,
        exclude_source_event_id: str | None = None,
        exclude_run_id: str | None = None,
    ) -> str:
        source_instance_id = _validated_id(
            source_instance_id, "source_instance_id"
        )
        activity_scope = _validated_id(activity_scope, "activity_scope")
        actor_external_id = _validated_id(
            actor_external_id, "actor_external_id"
        )
        if exclude_source_event_id is not None:
            exclude_source_event_id = _validated_id(
                exclude_source_event_id, "source_event_id"
            )
        if exclude_run_id is not None:
            exclude_run_id = _validated_id(exclude_run_id, "run_id")
        with self._lock, self._connect() as connection:
            state = self._state_row(connection)
            activation_id = state["activation_id"]
            if state["state"] not in {"active", "draining"} or not activation_id:
                return ""
            rows = connection.execute(
                """
                SELECT role, text FROM cognition_recovery_entries
                WHERE activation_id = ? AND source_instance_id = ?
                  AND activity_scope = ? AND actor_external_id = ?
                  AND (? IS NULL OR source_event_id != ?)
                  AND (? IS NULL OR run_id IS NULL OR run_id != ?)
                ORDER BY sequence DESC LIMIT ?
                """,
                (
                    activation_id,
                    source_instance_id,
                    activity_scope,
                    actor_external_id,
                    exclude_source_event_id,
                    exclude_source_event_id,
                    exclude_run_id,
                    exclude_run_id,
                    _MAX_CONTEXT_MESSAGES,
                ),
            ).fetchall()
        lines = [
            _context_role_label(str(row["role"])) + "：" + str(row["text"])
            for row in reversed(rows)
            if str(row["text"]).strip()
        ]
        return _bounded_tail("\n".join(lines), _MAX_CONTEXT_BYTES)

    @_translate_storage_errors
    def scope_for_source_event(
        self, source_event_id: str
    ) -> dict[str, str] | None:
        source_event_id = _validated_id(source_event_id, "source_event_id")
        with self._lock, self._connect() as connection:
            state = self._state_row(connection)
            activation_id = state["activation_id"]
            if state["state"] not in {"active", "draining"} or not activation_id:
                return None
            row = connection.execute(
                """
                SELECT source_instance_id, activity_scope,
                       actor_external_id, request_id
                FROM cognition_recovery_entries
                WHERE activation_id = ? AND source_event_id = ? AND role = 'user'
                ORDER BY sequence ASC LIMIT 1
                """,
                (activation_id, source_event_id),
            ).fetchone()
        if row is None:
            return None
        return {
            "source_instance_id": str(row["source_instance_id"]),
            "activity_scope": str(row["activity_scope"]),
            "actor_external_id": str(row["actor_external_id"]),
            "request_id": str(row["request_id"]),
        }

    @_translate_storage_errors
    def find_linked_information(
        self,
        *,
        information_id: str,
        final_hash: str,
    ) -> str | None:
        """Read back an observer-linked entry for owner import acknowledgement."""

        information_id = _validated_id(information_id, "information_id")
        final_hash = _validated_id(final_hash, "final_hash")
        with self._lock, self._connect() as connection:
            state = self._state_row(connection)
            activation_id = state["activation_id"]
            if state["state"] not in {"active", "draining"} or not activation_id:
                return None
            row = connection.execute(
                """
                SELECT activation_id FROM cognition_recovery_entries
                WHERE activation_id = ? AND source_information_id = ?
                  AND source_final_hash = ?
                """,
                (activation_id, information_id, final_hash),
            ).fetchone()
        return str(row["activation_id"]) if row is not None else None

    @_translate_storage_errors
    def begin_drain(
        self,
        *,
        activation_id: str,
        after_sequence: int = 0,
        limit: int = 50,
    ) -> dict[str, object]:
        activation_id = _validated_id(activation_id, "activation_id")
        if (
            not isinstance(after_sequence, int)
            or isinstance(after_sequence, bool)
            or after_sequence < 0
            or not isinstance(limit, int)
            or isinstance(limit, bool)
            or not 1 <= limit <= _MAX_DRAIN_LIMIT
        ):
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_drain_invalid"
            )
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            state = self._state_row(connection)
            if (
                state["state"] not in {"active", "draining"}
                or state["activation_id"] != activation_id
            ):
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_generation_mismatch"
                )
            if self._unlinked_entry_count(connection, activation_id) != 0:
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_replay_not_ready",
                    retryable=True,
                )
            current_watermark = self._watermark(connection, activation_id)
            drain_watermark = state["drain_watermark"]
            if state["state"] == "active":
                drain_watermark = current_watermark
                connection.execute(
                    """
                    UPDATE cognition_recovery_state
                    SET state = 'draining', drain_watermark = ?
                    WHERE singleton = 1
                    """,
                    (drain_watermark,),
                )
            elif (
                isinstance(drain_watermark, int)
                and after_sequence >= drain_watermark
                and current_watermark > drain_watermark
            ):
                drain_watermark = current_watermark
                connection.execute(
                    """
                    UPDATE cognition_recovery_state SET drain_watermark = ?
                    WHERE singleton = 1
                    """,
                    (drain_watermark,),
                )
            if not isinstance(drain_watermark, int):
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_state_invalid"
                )
            rows = connection.execute(
                """
                SELECT sequence, message_id, request_id, workspace_id, actor_id,
                       source_instance_id, activity_scope, actor_external_id,
                       role, text, attachments_json,
                       created_at_unix_ms, source_event_id,
                       source_information_id, source_revision,
                       source_final_hash, experience_order, run_id
                FROM cognition_recovery_entries
                WHERE activation_id = ? AND sequence > ? AND sequence <= ?
                  AND replay_confirmed_at_unix_ms IS NULL
                ORDER BY sequence ASC
                LIMIT ?
                """,
                (activation_id, after_sequence, drain_watermark, limit),
            ).fetchall()
            entries = [_entry_payload(row) for row in rows]
            confirmed_through = self._confirmed_through_sequence(
                connection, activation_id
            )
            next_after = (
                int(rows[-1]["sequence"])
                if rows
                else max(after_sequence, confirmed_through)
            )
            return {
                "contract": COGNITION_RECOVERY_CACHE_CONTRACT,
                "state": "draining",
                "activation_id": activation_id,
                "expected_watermark": drain_watermark,
                "confirmed_through_sequence": confirmed_through,
                "replay_resume_after_sequence": confirmed_through,
                "entries": entries,
                "next_after_sequence": next_after,
                "page_complete": next_after >= drain_watermark,
            }

    @_translate_storage_errors
    def confirm_replay(
        self,
        *,
        activation_id: str,
        confirmations: list[dict[str, object]],
    ) -> dict[str, object]:
        activation_id = _validated_id(activation_id, "activation_id")
        if not isinstance(confirmations, list) or not 1 <= len(confirmations) <= 100:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_replay_confirmation_invalid"
            )
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            state = self._state_row(connection)
            if state["state"] != "draining" or state["activation_id"] != activation_id:
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_generation_mismatch"
                )
            rows = connection.execute(
                """
                SELECT sequence, source_information_id, source_final_hash
                FROM cognition_recovery_entries
                WHERE activation_id = ? AND replay_confirmed_at_unix_ms IS NULL
                ORDER BY sequence ASC LIMIT ?
                """,
                (activation_id, len(confirmations)),
            ).fetchall()
            if len(rows) != len(confirmations):
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_replay_confirmation_invalid"
                )
            now = int(time.time() * 1000)
            for row, confirmation in zip(rows, confirmations, strict=True):
                expected_keys = {
                    "sequence",
                    "information_id",
                    "final_hash",
                    "formal_receipt_id",
                    "formal_revision",
                    "formal_readback_hash",
                }
                if not isinstance(confirmation, dict) or set(confirmation) != expected_keys:
                    raise CognitionRecoveryCacheError(
                        "beichen.cognition_recovery_cache_replay_confirmation_invalid"
                    )
                if (
                    confirmation["sequence"] != int(row["sequence"])
                    or confirmation["information_id"]
                    != str(row["source_information_id"])
                    or confirmation["final_hash"] != row["source_final_hash"]
                ):
                    raise CognitionRecoveryCacheError(
                        "beichen.cognition_recovery_cache_replay_out_of_order"
                    )
                receipt_id = _validated_id(
                    confirmation["formal_receipt_id"], "formal_receipt_id"
                )
                revision = _validated_id(
                    confirmation["formal_revision"], "formal_revision"
                )
                readback_hash = _validated_id(
                    confirmation["formal_readback_hash"], "formal_readback_hash"
                )
                connection.execute(
                    """
                    UPDATE cognition_recovery_entries
                    SET formal_receipt_id = ?, formal_revision = ?,
                        formal_readback_hash = ?, replay_confirmed_at_unix_ms = ?
                    WHERE activation_id = ? AND sequence = ?
                      AND replay_confirmed_at_unix_ms IS NULL
                    """,
                    (
                        receipt_id,
                        revision,
                        readback_hash,
                        now,
                        activation_id,
                        int(row["sequence"]),
                    ),
                )
            status = self._state_row(connection)
            watermark = self._watermark(connection, activation_id)
            return self._status_payload(
                status,
                watermark,
                self._entry_count(connection, activation_id),
                self._confirmed_entry_count(connection, activation_id),
                self._confirmed_through_sequence(connection, activation_id),
                self._unlinked_entry_count(connection, activation_id),
            )

    @_translate_storage_errors
    def confirm_close(
        self,
        *,
        activation_id: str,
        expected_watermark: int,
        confirmed_watermark: int,
        owner_probe_receipt_id: str,
        owner_readback_verified: bool,
    ) -> dict[str, object]:
        activation_id = _validated_id(activation_id, "activation_id")
        for value in (expected_watermark, confirmed_watermark):
            if not isinstance(value, int) or isinstance(value, bool) or value < 0:
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_confirmation_invalid"
                )
        owner_probe_receipt_id = _validated_id(
            owner_probe_receipt_id, "owner_probe_receipt_id"
        )
        if owner_readback_verified is not True:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_owner_probe_required"
            )
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            state = self._state_row(connection)
            current_watermark = self._watermark(connection, activation_id)
            unconfirmed = connection.execute(
                """
                SELECT COUNT(*) AS entry_count
                FROM cognition_recovery_entries
                WHERE activation_id = ? AND replay_confirmed_at_unix_ms IS NULL
                """,
                (activation_id,),
            ).fetchone()
            if (
                state["state"] != "draining"
                or state["activation_id"] != activation_id
                or state["drain_watermark"] != expected_watermark
                or confirmed_watermark != expected_watermark
                or current_watermark != expected_watermark
                or int(unconfirmed["entry_count"]) != 0
            ):
                raise CognitionRecoveryCacheError(
                    "beichen.cognition_recovery_cache_not_fully_confirmed",
                    retryable=True,
                )
            closed_at = int(time.time() * 1000)
            connection.execute(
                "DELETE FROM cognition_recovery_entries WHERE activation_id = ?",
                (activation_id,),
            )
            connection.execute(
                """
                UPDATE cognition_recovery_state
                SET state = 'inactive', activation_id = NULL, trigger = NULL,
                    incident_id = NULL, activated_at_unix_ms = NULL,
                    drain_watermark = NULL,
                    last_closed_activation_id = ?,
                    last_closed_watermark = ?,
                    last_owner_probe_receipt_id = ?, closed_at_unix_ms = ?
                WHERE singleton = 1
                """,
                (
                    activation_id,
                    expected_watermark,
                    owner_probe_receipt_id,
                    closed_at,
                ),
            )
            state = self._state_row(connection)
            closed_status = self._status_payload(state, 0, 0, 0, 0, 0)

        # The transaction above is the semantic close. WAL compaction is only
        # storage hygiene after that commit; a locked or unsupported checkpoint
        # must never turn an already-closed generation back into a reported
        # recovery failure.
        try:
            self._truncate_wal_after_close()
        except (OSError, sqlite3.Error, UnicodeError):
            pass
        return closed_status

    @staticmethod
    def _migrate_entry_scope_columns(connection: sqlite3.Connection) -> None:
        columns = {
            str(row["name"])
            for row in connection.execute(
                "PRAGMA table_info(cognition_recovery_entries)"
            ).fetchall()
        }
        migrations = (
            ("source_instance_id", "workspace_id"),
            ("activity_scope", "session_id"),
            ("actor_external_id", "actor_id"),
        )
        for target, legacy in migrations:
            if target not in columns:
                connection.execute(
                    f"ALTER TABLE cognition_recovery_entries ADD COLUMN {target} TEXT"
                )
                columns.add(target)
            if legacy in columns:
                connection.execute(
                    f"""
                    UPDATE cognition_recovery_entries
                    SET {target} = {legacy}
                    WHERE {target} IS NULL OR {target} = ''
                    """
                )
        missing = connection.execute(
            """
            SELECT COUNT(*) AS entry_count FROM cognition_recovery_entries
            WHERE source_instance_id IS NULL OR source_instance_id = ''
               OR activity_scope IS NULL OR activity_scope = ''
               OR actor_external_id IS NULL OR actor_external_id = ''
            """
        ).fetchone()
        if missing is not None and int(missing["entry_count"]) != 0:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_scope_migration_failed"
            )
        table = connection.execute(
            """
            SELECT sql FROM sqlite_master
            WHERE type = 'table' AND name = 'cognition_recovery_entries'
            """
        ).fetchone()
        table_sql = str(table["sql"] or "") if table is not None else ""
        if "'system'" not in table_sql:
            connection.execute(
                "ALTER TABLE cognition_recovery_entries "
                "RENAME TO cognition_recovery_entries_legacy_v1"
            )
            connection.execute(
                """
                CREATE TABLE cognition_recovery_entries (
                    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                    activation_id TEXT NOT NULL,
                    message_id TEXT NOT NULL UNIQUE,
                    source_event_id TEXT NOT NULL,
                    source_information_id TEXT NOT NULL UNIQUE,
                    source_revision TEXT NOT NULL,
                    source_final_hash TEXT,
                    experience_order INTEGER,
                    run_id TEXT,
                    request_id TEXT NOT NULL,
                    source_instance_id TEXT NOT NULL,
                    activity_scope TEXT NOT NULL,
                    actor_external_id TEXT NOT NULL,
                    workspace_id TEXT,
                    actor_id TEXT,
                    session_id TEXT,
                    role TEXT NOT NULL CHECK(
                        role IN ('user', 'assistant', 'system')
                    ),
                    text TEXT NOT NULL,
                    attachments_json TEXT NOT NULL,
                    created_at_unix_ms INTEGER NOT NULL,
                    formal_receipt_id TEXT,
                    formal_revision TEXT,
                    formal_readback_hash TEXT,
                    replay_confirmed_at_unix_ms INTEGER
                )
                """
            )
            connection.execute(
                """
                INSERT INTO cognition_recovery_entries(
                    sequence, activation_id, message_id, source_event_id,
                    source_information_id, source_revision, source_final_hash,
                    experience_order, run_id, request_id, source_instance_id,
                    activity_scope, actor_external_id, workspace_id, actor_id,
                    session_id, role, text, attachments_json,
                    created_at_unix_ms, formal_receipt_id, formal_revision,
                    formal_readback_hash, replay_confirmed_at_unix_ms
                )
                SELECT sequence, activation_id, message_id, source_event_id,
                       source_information_id, source_revision, source_final_hash,
                       experience_order, run_id, request_id, source_instance_id,
                       activity_scope, actor_external_id, workspace_id, actor_id,
                       session_id, role, text, attachments_json,
                       created_at_unix_ms, formal_receipt_id, formal_revision,
                       formal_readback_hash, replay_confirmed_at_unix_ms
                FROM cognition_recovery_entries_legacy_v1
                ORDER BY sequence ASC
                """
            )
            connection.execute("DROP TABLE cognition_recovery_entries_legacy_v1")

    def _connect(self, *, read_only: bool = False) -> sqlite3.Connection:
        connection = (
            sqlite3.connect(
                f"{sqlite_file_uri(self._path)}?mode=ro",
                uri=True,
                timeout=5.0,
            )
            if read_only
            else sqlite3.connect(self._path, timeout=5.0)
        )
        connection.row_factory = sqlite3.Row
        connection.execute("PRAGMA busy_timeout = 5000")
        if not read_only:
            connection.execute("PRAGMA secure_delete = ON")
        return connection

    def _truncate_wal_after_close(self) -> None:
        with self._connect() as connection:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()

    @staticmethod
    def _state_row(connection: sqlite3.Connection) -> sqlite3.Row:
        row = connection.execute(
            "SELECT * FROM cognition_recovery_state WHERE singleton = 1"
        ).fetchone()
        if row is None or row["state"] not in _VALID_STATES:
            raise CognitionRecoveryCacheError(
                "beichen.cognition_recovery_cache_state_invalid"
            )
        return row

    @staticmethod
    def _watermark(connection: sqlite3.Connection, activation_id: object) -> int:
        if not isinstance(activation_id, str) or not activation_id:
            return 0
        row = connection.execute(
            """
            SELECT COALESCE(MAX(sequence), 0) AS watermark
            FROM cognition_recovery_entries WHERE activation_id = ?
            """,
            (activation_id,),
        ).fetchone()
        return int(row["watermark"])

    @staticmethod
    def _entry_count(connection: sqlite3.Connection, activation_id: object) -> int:
        if not isinstance(activation_id, str) or not activation_id:
            return 0
        row = connection.execute(
            """
            SELECT COUNT(*) AS entry_count FROM cognition_recovery_entries
            WHERE activation_id = ?
            """,
            (activation_id,),
        ).fetchone()
        return int(row["entry_count"])

    @staticmethod
    def _confirmed_entry_count(
        connection: sqlite3.Connection, activation_id: object
    ) -> int:
        if not isinstance(activation_id, str) or not activation_id:
            return 0
        row = connection.execute(
            """
            SELECT COUNT(*) AS entry_count FROM cognition_recovery_entries
            WHERE activation_id = ? AND replay_confirmed_at_unix_ms IS NOT NULL
            """,
            (activation_id,),
        ).fetchone()
        return int(row["entry_count"])

    @staticmethod
    def _unlinked_entry_count(
        connection: sqlite3.Connection, activation_id: object
    ) -> int:
        if not isinstance(activation_id, str) or not activation_id:
            return 0
        row = connection.execute(
            """
            SELECT COUNT(*) AS entry_count FROM cognition_recovery_entries
            WHERE activation_id = ? AND source_final_hash IS NULL
            """,
            (activation_id,),
        ).fetchone()
        return int(row["entry_count"])

    @staticmethod
    def _confirmed_through_sequence(
        connection: sqlite3.Connection, activation_id: object
    ) -> int:
        if not isinstance(activation_id, str) or not activation_id:
            return 0
        row = connection.execute(
            """
            SELECT MIN(sequence) AS first_sequence,
                   MIN(CASE WHEN replay_confirmed_at_unix_ms IS NULL
                            THEN sequence END) AS first_unconfirmed,
                   MAX(sequence) AS watermark
            FROM cognition_recovery_entries WHERE activation_id = ?
            """,
            (activation_id,),
        ).fetchone()
        first_sequence = row["first_sequence"]
        if first_sequence is None:
            return 0
        first_unconfirmed = row["first_unconfirmed"]
        if first_unconfirmed is not None:
            return int(first_unconfirmed) - 1
        return int(row["watermark"])

    @staticmethod
    def _status_payload(
        state: sqlite3.Row,
        watermark: int,
        entry_count: int,
        confirmed_count: int = 0,
        confirmed_through_sequence: int = 0,
        unlinked_count: int = 0,
    ) -> dict[str, object]:
        return {
            "contract": COGNITION_RECOVERY_CACHE_CONTRACT,
            "state": str(state["state"]),
            "active": state["state"] in {"active", "draining"},
            "activation_id": state["activation_id"],
            "trigger": state["trigger"],
            "incident_id": state["incident_id"],
            "activated_at_unix_ms": state["activated_at_unix_ms"],
            "watermark": watermark,
            "pending_entry_count": entry_count - confirmed_count,
            "confirmed_entry_count": confirmed_count,
            "unlinked_entry_count": unlinked_count,
            "confirmed_through_sequence": confirmed_through_sequence,
            "replay_resume_after_sequence": confirmed_through_sequence,
            "drain_watermark": state["drain_watermark"],
            "last_closed_activation_id": state["last_closed_activation_id"],
            "last_closed_watermark": state["last_closed_watermark"],
            "last_owner_probe_receipt_id": state["last_owner_probe_receipt_id"],
            "closed_at_unix_ms": state["closed_at_unix_ms"],
        }


def _validated_id(value: object, field: str) -> str:
    if (
        not isinstance(value, str)
        or not value.strip()
        or value != value.strip()
        or len(value.encode("utf-8")) > _MAX_ID_BYTES
        or any(ord(character) < 32 for character in value)
    ):
        raise CognitionRecoveryCacheError(
            f"beichen.cognition_recovery_cache_{field}_invalid"
        )
    return value


def _bounded_tail(value: str, limit: int) -> str:
    encoded = value.encode("utf-8")
    if len(encoded) <= limit:
        return value
    tail = encoded[-limit:]
    while tail and tail[0] & 0xC0 == 0x80:
        tail = tail[1:]
    return "[较早的恢复暂存上下文已省略]\n" + tail.decode("utf-8", errors="strict")


def _context_role_label(role: str) -> str:
    return {
        "user": "用户",
        "assistant": "北辰中枢",
        "system": "修复系统",
    }.get(role, "修复系统")


def _entry_payload(row: sqlite3.Row) -> dict[str, object]:
    return {
        "sequence": int(row["sequence"]),
        "message_id": str(row["message_id"]),
        "source_event_id": str(row["source_event_id"]),
        "information_id": str(row["source_information_id"]),
        "source_revision": str(row["source_revision"]),
        "final_hash": row["source_final_hash"],
        "experience_order": row["experience_order"],
        "run_id": row["run_id"],
        "request_id": str(row["request_id"]),
        "source_instance_id": str(row["source_instance_id"]),
        "activity_scope": str(row["activity_scope"]),
        "actor_external_id": str(row["actor_external_id"]),
        "role": str(row["role"]),
        "text": str(row["text"]),
        "attachments": json.loads(str(row["attachments_json"])),
        "created_at_unix_ms": int(row["created_at_unix_ms"]),
    }


class CognitionRecoveryContextProvider:
    provider_id = "beichen.cognition_recovery_cache"

    def __init__(self, cache: CognitionRecoveryCache) -> None:
        self._cache = cache

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        try:
            if not self._cache.is_active():
                return []
            context = self._cache.session_context_for_query(
                source_instance_id=query.source_instance_id,
                activity_scope=query.session_id,
                actor_external_id=query.actor_external_id,
                exclude_source_event_id=str(query.root_event_id),
                exclude_run_id=str(query.run_id),
            )
        except CognitionRecoveryCacheError:
            return []
        content = (
            "[认知修复隔离]\n正式认知系统当前处于隔离状态。"
            "不得声称已读取正式记忆，不得把以下暂存内容当作正式记忆；"
            "以下仅是当前会话的有限暂存窗口，不代表完整恢复缓存、"
            "未读数量或全部历史；可以依靠它继续受限对话和检修。"
        )
        if context:
            content += "\n[同会话修复暂存]\n" + context
        return [
            ContextFragment(
                fragment_id=f"cognition-recovery:{query.run_id}",
                provider_id=self.provider_id,
                category="cognition_recovery_context",
                content=content,
                priority=9_500,
                relevance=1.0,
                provenance="recovery:isolated_sqlite",
                metadata={
                    "whole_segment": True,
                    "formal_memory": False,
                    "scope": "same_session_bounded_window",
                    "cache_inventory_disclosed": False,
                },
            )
        ]


__all__ = [
    "COGNITION_RECOVERY_CACHE_ARM_OPERATION",
    "COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION",
    "COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION",
    "COGNITION_RECOVERY_CACHE_CONFIRM_REPLAY_OPERATION",
    "COGNITION_RECOVERY_CACHE_CONTRACT",
    "COGNITION_RECOVERY_CACHE_STATUS_OPERATION",
    "CognitionRecoveryCache",
    "CognitionRecoveryContextProvider",
    "CognitionRecoveryCacheError",
    "FORMAL_QUARANTINE_TRIGGER",
    "MANUAL_REPAIR_TRIGGER",
]
