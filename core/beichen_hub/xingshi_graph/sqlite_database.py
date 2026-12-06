from __future__ import annotations

import os
import sqlite3
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path
from typing import Any, Literal, Mapping
from urllib.parse import quote

from ..contracts import utc_now
from ..errors import (
    HUB_XINGSHI_DATABASE_FAILED,
    HUB_XINGSHI_SCHEMA_UNSUPPORTED,
    HubRuntimeError,
)


def sqlite_file_uri(path: str | Path) -> str:
    resolved = Path(path).resolve()
    if os.name == "nt":
        raw_path = str(resolved)
        if raw_path.startswith("\\\\?\\UNC\\"):
            unc_path = raw_path[8:].replace("\\", "/")
            return f"file:////{quote(unc_path, safe='/')}"
        if (
            raw_path.startswith("\\\\?\\") and len(raw_path) >= 6 and raw_path[5] == ":"
        ):
            resolved = Path(raw_path[4:])
        elif raw_path.startswith("\\\\"):
            unc_path = raw_path[2:].replace("\\", "/")
            return f"file:////{quote(unc_path, safe='/')}"
    return resolved.as_uri()


class SQLiteTransactionAdmissionBusy(RuntimeError):
    """A bounded write transaction did not obtain its owner lock or SQLite writer."""


class SQLiteDatabase:
    def __init__(
        self,
        path: str | Path,
        *,
        schema_name: str,
        supported_schema_version: int,
        schema_sql: str,
        busy_timeout_ms: int,
        database_failed_code: str = HUB_XINGSHI_DATABASE_FAILED,
        schema_unsupported_code: str = HUB_XINGSHI_SCHEMA_UNSUPPORTED,
        migrations: Mapping[int, str] | None = None,
        schema_validator: Callable[[sqlite3.Connection], None] | None = None,
    ) -> None:
        self.path = Path(path).resolve()
        self.schema_name = schema_name
        self._supported_schema_version = supported_schema_version
        self._schema_sql = schema_sql
        self._busy_timeout_ms = busy_timeout_ms
        self._database_failed_code = database_failed_code
        self._schema_unsupported_code = schema_unsupported_code
        self._migrations = dict(migrations or {})
        self._schema_validator = schema_validator
        self._lock = threading.RLock()
        self._backup_condition = threading.Condition(self._lock)
        self._online_backups: dict[str, tuple[int, threading.Event]] = {}
        self._connection: sqlite3.Connection | None = None
        self._last_write_at: datetime | None = None
        self._last_error: str | None = None
        self._integrity_progress: Callable[[str], None] | None = None
        self._startup_progress: Callable[[str], None] | None = None

    def bind_integrity_progress(
        self,
        callback: Callable[[str], None],
    ) -> None:
        with self._lock:
            if self._connection is not None:
                raise RuntimeError("integrity progress must bind before database start")
            self._integrity_progress = callback

    def bind_startup_progress(
        self,
        callback: Callable[[str], None],
    ) -> None:
        with self._lock:
            if self._connection is not None:
                raise RuntimeError("startup progress must bind before database start")
            self._startup_progress = callback

    def end_startup_progress(self) -> None:
        with self._lock:
            connection = self._connection
            self._startup_progress = None
            if connection is not None:
                try:
                    connection.set_progress_handler(None, 0)
                except sqlite3.Error:
                    pass

    @property
    def started(self) -> bool:
        with self._lock:
            return self._connection is not None

    def start(self) -> None:
        with self._lock:
            if self._connection is not None:
                return
            self.path.parent.mkdir(parents=True, exist_ok=True)
            try:
                connection = sqlite3.connect(
                    self.path,
                    timeout=self._busy_timeout_ms / 1000,
                    check_same_thread=False,
                    isolation_level=None,
                )
                connection.row_factory = sqlite3.Row
                startup_progress = self._startup_progress
                last_progress_at = time.monotonic()

                def report_startup_progress() -> int:
                    nonlocal last_progress_at
                    now = time.monotonic()
                    if (
                        startup_progress is not None
                        and now - last_progress_at >= 1.0
                    ):
                        try:
                            startup_progress(self.schema_name)
                        except Exception:
                            pass
                        last_progress_at = now
                    return 0

                if startup_progress is not None:
                    connection.set_progress_handler(report_startup_progress, 50_000)
                connection.execute(f"PRAGMA busy_timeout = {self._busy_timeout_ms}")
                connection.execute("PRAGMA foreign_keys = ON")
                connection.execute("PRAGMA journal_mode = WAL")
                connection.execute("PRAGMA synchronous = FULL")
                self._connection = connection
                self._validate_or_set_schema_version()
                self._last_error = None
            except Exception as exc:
                if "connection" in locals():
                    connection.close()
                self._connection = None
                self._last_error = self._error_summary(exc)
                if isinstance(exc, HubRuntimeError):
                    raise
                raise HubRuntimeError(
                    self._database_failed_code,
                    f"The {self.schema_name} database could not start.",
                ) from exc

    def stop(self, *, checkpoint: bool = True) -> None:
        with self._lock:
            connection = self._connection
            if connection is None:
                return
            for thread_id, cancelled in self._online_backups.values():
                cancelled.set()
                if thread_id == threading.get_ident():
                    raise RuntimeError("an online-backup callback cannot close its source")
            # This is an ordinary owner-requested stop, never a backup step.
            # Cancel pinned readers before close; wait releases the normal IO lock.
            while self._online_backups:
                self._backup_condition.wait()
            try:
                if checkpoint:
                    connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
                connection.close()
            finally:
                self._connection = None

    def online_backup_into(
        self,
        destination: sqlite3.Connection,
        *,
        maximum_bytes: int,
        deadline_seconds: float,
        check_scope: Callable[[], None],
        pages_per_step: int = 16,
    ) -> dict[str, Any]:
        """Capture the live owner connection, without a path reopen or source fence.

        The caller owns a new, private destination connection and must discard it
        on failure. This port does not validate or authorize a destination path.
        It must not be exposed as a model-selected connection or SQL operation.
        """
        if (
            isinstance(maximum_bytes, bool)
            or not isinstance(maximum_bytes, int)
            or not 1 <= maximum_bytes <= 2_147_483_647
            or isinstance(deadline_seconds, bool)
            or not isinstance(deadline_seconds, (int, float))
            or not 0 < deadline_seconds <= 180
            or isinstance(pages_per_step, bool)
            or not isinstance(pages_per_step, int)
            or not 1 <= pages_per_step <= 64
            or not isinstance(destination, sqlite3.Connection)
            or not callable(check_scope)
        ):
            raise ValueError("invalid online-backup budget or destination")
        if sqlite3.threadsafety != 3:
            raise HubRuntimeError(
                "xingshi.migration.capture_thread_mode_unsupported",
                "The SQLite runtime cannot share its live source connection safely.",
            )
        check_scope()
        started_at = utc_now()
        deadline = time.monotonic() + deadline_seconds
        token = uuid.uuid4().hex
        cancelled = threading.Event()
        with self._lock:
            source = self._require_connection()
            if source is destination or destination.in_transaction:
                raise ValueError("online backup requires a distinct private destination")
            if self._online_backups:
                raise HubRuntimeError(
                    "xingshi.migration.capture_busy",
                    "A bounded snapshot is already reading this source.",
                )
            page_size = int(source.execute("PRAGMA page_size").fetchone()[0])
            source_pages = int(source.execute("PRAGMA page_count").fetchone()[0])
            if page_size < 512 or page_size > 65_536 or source_pages * page_size > maximum_bytes:
                raise HubRuntimeError(
                    "xingshi.migration.capture_budget_exceeded",
                    "The source snapshot exceeds this operation's byte budget.",
                )
            self._online_backups[token] = (threading.get_ident(), cancelled)
        try:
            if destination.execute("SELECT 1 FROM sqlite_schema LIMIT 1").fetchone() is not None:
                raise ValueError("online backup requires an empty private destination")
            destination.execute(f"PRAGMA page_size = {page_size}")
            destination.execute(f"PRAGMA max_page_count = {maximum_bytes // page_size}")

            def check_progress(status: int, remaining: int, total: int) -> None:
                del status, remaining
                if cancelled.is_set():
                    raise HubRuntimeError(
                        "xingshi.migration.capture_cancelled",
                        "The source owner cancelled this snapshot before closing.",
                    )
                if time.monotonic() >= deadline:
                    raise HubRuntimeError(
                        "xingshi.migration.capture_timeout",
                        "The snapshot did not settle within its bounded deadline.",
                    )
                if total < 0 or total * page_size > maximum_bytes:
                    raise HubRuntimeError(
                        "xingshi.migration.capture_budget_exceeded",
                        "The source grew beyond this operation's byte budget.",
                    )
                check_scope()

            # No wrapper lock spans backup: ordinary same-connection transactions
            # can run between SQLite's short page-copy steps, including WAL writes.
            source.backup(destination, pages=pages_per_step, progress=check_progress, sleep=0.001)
            check_progress(sqlite3.SQLITE_DONE, 0, int(destination.execute("PRAGMA page_count").fetchone()[0]))
            actual_page_size = int(destination.execute("PRAGMA page_size").fetchone()[0])
            actual_pages = int(destination.execute("PRAGMA page_count").fetchone()[0])
            if actual_page_size != page_size or actual_pages * actual_page_size > maximum_bytes:
                raise HubRuntimeError(
                    "xingshi.migration.capture_budget_exceeded",
                    "The completed snapshot exceeds its declared byte budget.",
                )
            with self._lock:
                if self._connection is not source or cancelled.is_set():
                    raise HubRuntimeError(
                        "xingshi.migration.capture_cancelled",
                        "The source owner changed before snapshot release.",
                    )
            check_scope()
            return {
                "schema_version": 1,
                "source_owner": self.schema_name,
                "sqlite_version": sqlite3.sqlite_version,
                "capture_started_at": started_at.isoformat(),
                "capture_completed_at": utc_now().isoformat(),
                "sqlite_schema_version": int(destination.execute("PRAGMA schema_version").fetchone()[0]),
                "sqlite_user_version": int(destination.execute("PRAGMA user_version").fetchone()[0]),
                "page_size": actual_page_size,
                "page_count": actual_pages,
                "snapshot_bytes": actual_pages * actual_page_size,
                "cross_store_atomic": False,
            }
        finally:
            with self._lock:
                self._online_backups.pop(token, None)
                self._backup_condition.notify_all()

    @contextmanager
    def transaction(
        self,
        *,
        timeout_seconds: float | None = None,
        admission_timeout_seconds: float | None = None,
    ) -> Iterator[sqlite3.Connection]:
        """Open a write transaction, optionally bounding just admission or the whole operation."""
        if timeout_seconds is not None and admission_timeout_seconds is not None:
            raise ValueError("SQLite transaction accepts only one timeout")
        admission_only = admission_timeout_seconds is not None
        budget = admission_timeout_seconds if admission_only else timeout_seconds
        deadline = None if budget is None else time.monotonic() + budget
        if budget is not None and budget <= 0:
            raise ValueError("SQLite transaction timeout must be positive")
        acquired = (
            self._lock.acquire() if deadline is None
            else self._lock.acquire(timeout=max(0, deadline - time.monotonic()))
        )
        if not acquired:
            if admission_only:
                raise SQLiteTransactionAdmissionBusy("SQLite owner transaction admission timed out")
            raise TimeoutError("SQLite owner transaction admission timed out")
        previous_timeout = None
        connection = None
        try:
            connection = self._require_connection()
            if admission_only and connection.in_transaction:
                raise RuntimeError("SQLite owner connection already has a transaction")
            if deadline is not None:
                if admission_only and time.monotonic() >= deadline:
                    raise SQLiteTransactionAdmissionBusy("SQLite owner transaction admission timed out")
                previous_timeout = connection.execute("PRAGMA busy_timeout").fetchone()[0]
                remaining_ms = max(0 if admission_only else 1, int((deadline - time.monotonic()) * 1000))
                connection.execute(f"PRAGMA busy_timeout = {min(previous_timeout, remaining_ms)}")
                if not admission_only:
                    connection.set_progress_handler(lambda: int(time.monotonic() >= deadline), 1000)
            admitted = False
            try:
                try:
                    connection.execute("BEGIN IMMEDIATE")
                except sqlite3.OperationalError as exc:
                    if (
                        admission_only and not connection.in_transaction
                        and getattr(exc, "sqlite_errorcode", None) == sqlite3.SQLITE_BUSY
                    ):
                        raise SQLiteTransactionAdmissionBusy("SQLite writer admission busy") from exc
                    raise
                admitted = True
                if admission_only:
                    # The contention budget ends at BEGIN; do not change body or commit policy.
                    connection.execute(f"PRAGMA busy_timeout = {previous_timeout}")
                    previous_timeout = None
                yield connection
                if not admission_only and deadline is not None and time.monotonic() >= deadline:
                    raise TimeoutError("SQLite owner transaction processing timed out")
                connection.execute("COMMIT")
                self._last_write_at = utc_now()
                self._last_error = None
            except Exception as exc:
                if admission_only and not admitted and isinstance(exc, SQLiteTransactionAdmissionBusy):
                    # No write transaction was opened; this does not degrade database health.
                    raise
                if not admission_only and deadline is not None:
                    connection.set_progress_handler(None, 0)
                try:
                    connection.execute("ROLLBACK")
                except sqlite3.Error:
                    pass
                self._last_error = self._error_summary(exc)
                raise
        finally:
            try:
                if connection is not None and previous_timeout is not None:
                    if not admission_only:
                        connection.set_progress_handler(None, 0)
                    connection.execute(f"PRAGMA busy_timeout = {previous_timeout}")
            finally:
                self._lock.release()

    def read_all(
        self,
        sql: str,
        parameters: tuple[Any, ...] = (),
    ) -> list[sqlite3.Row]:
        with self._lock:
            try:
                rows = (
                    self._require_connection()
                    .execute(
                        sql,
                        parameters,
                    )
                    .fetchall()
                )
                self._last_error = None
                return rows
            except Exception as exc:
                self._last_error = self._error_summary(exc)
                raise

    def read_one(
        self,
        sql: str,
        parameters: tuple[Any, ...] = (),
    ) -> sqlite3.Row | None:
        rows = self.read_all(sql, parameters)
        return rows[0] if rows else None

    def iter_rows(
        self,
        sql: str,
        parameters: tuple[Any, ...] = (),
        *,
        batch_size: int = 128,
    ) -> Iterator[sqlite3.Row]:
        if (
            isinstance(batch_size, bool)
            or not isinstance(batch_size, int)
            or batch_size < 1
        ):
            raise ValueError("SQLite row batch size must be positive")
        with self._lock:
            cursor: sqlite3.Cursor | None = None
            try:
                cursor = self._require_connection().execute(
                    sql,
                    parameters,
                )
                while True:
                    rows = cursor.fetchmany(batch_size)
                    if not rows:
                        break
                    yield from rows
                self._last_error = None
            except Exception as exc:
                self._last_error = self._error_summary(exc)
                raise
            finally:
                if cursor is not None:
                    cursor.close()

    def checkpoint(self, *, truncate: bool = False) -> dict[str, Any]:
        if not self._lock.acquire(blocking=False):
            return {"status": "busy"}
        try:
            connection = self._require_connection()
            mode = "TRUNCATE" if truncate else "PASSIVE"
            row = connection.execute(f"PRAGMA wal_checkpoint({mode})").fetchone()
            return {
                "status": "completed",
                "mode": mode.lower(),
                "busy": int(row[0]) if row is not None else 0,
                "log_frames": int(row[1]) if row is not None else 0,
                "checkpointed_frames": (int(row[2]) if row is not None else 0),
            }
        finally:
            self._lock.release()

    def inspect_file_integrity(
        self,
        path: str | Path | None = None,
    ) -> Literal["missing", "ok", "failed"]:
        with self._lock:
            return self._inspect_file_integrity_locked(
                self.path if path is None else Path(path).resolve()
            )

    def quarantine_corrupt_file(self) -> Path:
        with self._lock:
            if self._connection is not None:
                raise HubRuntimeError(
                    self._database_failed_code,
                    f"The running {self.schema_name} database cannot be quarantined.",
                )
            if self._inspect_file_integrity_locked(self.path) != "failed":
                raise HubRuntimeError(
                    self._database_failed_code,
                    f"The {self.schema_name} database is not a confirmed corrupt file.",
                )
            token = utc_now().strftime("%Y%m%dT%H%M%S%fZ") + "-" + uuid.uuid4().hex
            quarantine_path = self.path.with_name(f"{self.path.name}.corrupt-{token}")
            moves: list[tuple[Path, Path]] = []
            for suffix in ("-shm", "-wal"):
                source = Path(f"{self.path}{suffix}")
                if source.exists():
                    moves.append((source, Path(f"{quarantine_path}{suffix}")))
            moves.append((self.path, quarantine_path))
            completed: list[tuple[Path, Path]] = []
            try:
                for source, destination in moves:
                    os.replace(source, destination)
                    completed.append((source, destination))
            except OSError as exc:
                for source, destination in reversed(completed):
                    try:
                        os.replace(destination, source)
                    except OSError:
                        pass
                raise HubRuntimeError(
                    self._database_failed_code,
                    f"The corrupt {self.schema_name} database could not be "
                    "quarantined.",
                ) from exc
            return quarantine_path

    def health(self, *, table_counts: tuple[str, ...]) -> dict[str, Any]:
        with self._lock:
            started = self._connection is not None
            last_write_at = self._last_write_at
            last_error = self._last_error
            if not started:
                return {
                    "status": "stopped",
                    "database": self.schema_name,
                    "file_bytes": self._file_size(self.path),
                    "wal_bytes": self._file_size(Path(f"{self.path}-wal")),
                    "last_write_at": (
                        last_write_at.isoformat() if last_write_at is not None else None
                    ),
                    "last_error": last_error,
                    "quick_check": "not_run",
                    "row_counts": {},
                }
            connection = self._require_connection()
            try:
                quick_row = connection.execute("PRAGMA quick_check").fetchone()
                quick_check = str(quick_row[0]) if quick_row is not None else "unknown"
                counts = {
                    table: int(
                        connection.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[
                            0
                        ]
                    )
                    for table in table_counts
                }
                connection_settings = {
                    "journal_mode": str(
                        connection.execute("PRAGMA journal_mode").fetchone()[0]
                    ),
                    "synchronous": int(
                        connection.execute("PRAGMA synchronous").fetchone()[0]
                    ),
                    "foreign_keys": bool(
                        connection.execute("PRAGMA foreign_keys").fetchone()[0]
                    ),
                    "busy_timeout_ms": int(
                        connection.execute("PRAGMA busy_timeout").fetchone()[0]
                    ),
                }
            except Exception as exc:
                quick_check = "error"
                counts = {}
                connection_settings = {}
                self._last_error = self._error_summary(exc)
                last_error = self._last_error
            return {
                "status": (
                    "healthy"
                    if quick_check == "ok" and last_error is None
                    else "degraded"
                ),
                "database": self.schema_name,
                "file_bytes": self._file_size(self.path),
                "wal_bytes": self._file_size(Path(f"{self.path}-wal")),
                "last_write_at": (
                    last_write_at.isoformat() if last_write_at is not None else None
                ),
                "last_error": last_error,
                "quick_check": quick_check,
                "row_counts": counts,
                "connection_settings": connection_settings,
            }

    def _validate_or_set_schema_version(self) -> None:
        connection = self._require_connection()
        schema_meta_exists = connection.execute(
            """
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'schema_meta'
            """
        ).fetchone()
        if schema_meta_exists is None:
            self._install_fresh_schema()
            return
        row = connection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()
        if row is None:
            self._install_fresh_schema()
            return
        try:
            existing = int(row["value"])
        except (TypeError, ValueError) as exc:
            raise HubRuntimeError(
                self._schema_unsupported_code,
                f"The {self.schema_name} schema version is invalid.",
            ) from exc
        if existing > self._supported_schema_version:
            raise HubRuntimeError(
                self._schema_unsupported_code,
                f"The {self.schema_name} schema is newer than this runtime.",
            )
        if existing < self._supported_schema_version:
            self._migrate(existing)
            return
        self._reconcile_schema()

    def _install_fresh_schema(self) -> None:
        connection = self._require_connection()
        try:
            connection.executescript("BEGIN IMMEDIATE;\n" + self._schema_sql)
            connection.execute(
                """
                INSERT INTO schema_meta(key, value) VALUES(?, ?)
                ON CONFLICT(key) DO UPDATE SET value = excluded.value
                """,
                ("schema_version", str(self._supported_schema_version)),
            )
            self._validate_schema(connection)
            connection.execute("COMMIT")
        except Exception:
            try:
                connection.execute("ROLLBACK")
            except sqlite3.Error:
                pass
            raise

    def _migrate(self, existing: int) -> None:
        connection = self._require_connection()
        current = existing
        script = ["BEGIN IMMEDIATE;"]
        while current < self._supported_schema_version:
            migration = self._migrations.get(current)
            if migration is None:
                raise HubRuntimeError(
                    self._schema_unsupported_code,
                    f"No migration is available for {self.schema_name} schema "
                    f"{current}.",
                )
            next_version = current + 1
            script.extend(
                (
                    migration,
                    "UPDATE schema_meta "
                    f"SET value = '{next_version}' "
                    "WHERE key = 'schema_version';",
                )
            )
            current = next_version
        script.append(self._schema_sql)
        try:
            connection.executescript("\n".join(script))
            self._validate_schema(connection)
            connection.execute("COMMIT")
        except Exception:
            try:
                connection.execute("ROLLBACK")
            except sqlite3.Error:
                pass
            raise

    def _reconcile_schema(self) -> None:
        connection = self._require_connection()
        try:
            connection.executescript("BEGIN IMMEDIATE;\n" + self._schema_sql)
            self._validate_schema(connection)
            connection.execute("COMMIT")
        except Exception:
            try:
                connection.execute("ROLLBACK")
            except sqlite3.Error:
                pass
            raise

    def _validate_schema(self, connection: sqlite3.Connection) -> None:
        if self._schema_validator is not None:
            self._schema_validator(connection)

    def _require_connection(self) -> sqlite3.Connection:
        if self._connection is None:
            raise HubRuntimeError(
                self._database_failed_code,
                f"The {self.schema_name} database is not running.",
            )
        return self._connection

    def _inspect_file_integrity_locked(
        self,
        path: Path,
    ) -> Literal["missing", "ok", "failed"]:
        if not path.exists():
            return "missing"
        connection: sqlite3.Connection | None = None
        try:
            connection = self._connect_existing(path)
            progress = self._integrity_progress
            last_progress_at = time.monotonic()

            def report_progress() -> int:
                nonlocal last_progress_at
                now = time.monotonic()
                if progress is not None and now - last_progress_at >= 1.0:
                    try:
                        progress(self.schema_name)
                    except Exception:
                        pass
                    last_progress_at = now
                return 0

            if progress is not None:
                connection.set_progress_handler(report_progress, 50_000)
            rows = connection.execute("PRAGMA integrity_check").fetchall()
            if len(rows) == 1 and str(rows[0][0]).strip().casefold() == "ok":
                return "ok"
            return "failed"
        except sqlite3.DatabaseError as exc:
            if self._is_corruption_error(exc):
                return "failed"
            raise HubRuntimeError(
                self._database_failed_code,
                f"The {self.schema_name} database integrity could not be "
                "checked safely.",
            ) from exc
        finally:
            if connection is not None:
                connection.set_progress_handler(None, 0)
                connection.close()

    def _connect_existing(
        self,
        path: Path,
    ) -> sqlite3.Connection:
        connection = sqlite3.connect(
            f"{sqlite_file_uri(path)}?mode=rw",
            uri=True,
            timeout=self._busy_timeout_ms / 1000,
            check_same_thread=False,
            isolation_level=None,
        )
        connection.row_factory = sqlite3.Row
        connection.execute(f"PRAGMA busy_timeout = {self._busy_timeout_ms}")
        return connection

    @staticmethod
    def _is_corruption_error(exc: sqlite3.DatabaseError) -> bool:
        message = str(exc).casefold()
        return any(
            marker in message
            for marker in (
                "database corruption",
                "database disk image is malformed",
                "file is encrypted or is not a database",
                "file is not a database",
                "is malformed",
                "unsupported file format",
            )
        )

    @staticmethod
    def _file_size(path: Path) -> int:
        try:
            return os.path.getsize(path)
        except OSError:
            return 0

    @staticmethod
    def _error_summary(exc: Exception) -> str:
        if isinstance(exc, HubRuntimeError):
            return exc.code
        return type(exc).__name__
