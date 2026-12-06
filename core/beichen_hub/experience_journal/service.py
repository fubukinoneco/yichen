from __future__ import annotations

import json
import os
import sqlite3
import time
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager
from datetime import datetime, timedelta
from pathlib import Path
from threading import Condition, RLock
from typing import Any
from uuid import uuid4

from ..contracts.common import ensure_utc, utc_now
from ..errors import HubRuntimeError
from .config import ExperienceJournalConfig, ExperienceJournalConfigStore
from .contracts import (
    ExperienceAppendRequest,
    ExperienceBatchReceipt,
    ExperienceCheckpointReceipt,
    ExperienceConflict,
    ExperienceHealth,
    ExperienceLifecycleStatus,
    ExperienceObjectReference,
    ExperiencePage,
    ExperienceProvenance,
    ExperienceReadItem,
    ExperienceReceipt,
    ExperienceShutdownReceipt,
    ExperienceShutdownStatus,
    ExperienceSnapshotManifest,
)
from .database import (
    create_experience_journal_database,
    preflight_experience_journal_database,
)
from .errors import (
    HUB_EXPERIENCE_BUSY_TIMEOUT,
    HUB_EXPERIENCE_CORRUPTED,
    HUB_EXPERIENCE_DATABASE_FAILED,
    HUB_EXPERIENCE_IMPORT_INVALID,
    HUB_EXPERIENCE_INTEGRITY_FAILED,
    HUB_EXPERIENCE_NOT_RUNNING,
    HUB_EXPERIENCE_REPAIR_REQUIRED,
    HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
    HUB_EXPERIENCE_STOPPING,
    HUB_EXPERIENCE_STOP_TIMEOUT,
)
from .repository import ExperienceJournalRepository
from .schema import EXPERIENCE_JOURNAL_SCHEMA_VERSION
from .migration import MIGRATION_PRODUCER, MigrationJournalSource, append_migration_page, migration_journal_receipt


_SHUTDOWN_MANIFEST_VERSION = "1.0"


class ExperienceJournalService:
    component_name = "experience_journal"

    def __init__(
        self,
        *,
        config: ExperienceJournalConfig | None = None,
        config_dir: str | Path | None = None,
        clock: Callable[[], datetime] = utc_now,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self.config = config or ExperienceJournalConfigStore(config_dir).load()
        self.database_path = ExperienceJournalConfigStore.database_path(self.config)
        self.shutdown_manifest_path = (
            ExperienceJournalConfigStore.shutdown_manifest_path(self.config)
        )
        self._clock = clock
        self._database = create_experience_journal_database(self.config)
        self.repository = ExperienceJournalRepository(
            self._database,
            self.config,
            clock=clock,
        )
        self._condition = Condition(RLock())
        self._status = ExperienceLifecycleStatus.STOPPED
        self._active_operations = 0
        self._startup_generation = 0
        self._last_high_watermark = 0
        self._last_full_integrity_at: datetime | None = None
        self._last_error_code: str | None = None
        self._last_shutdown: ExperienceShutdownReceipt | None = None

    @property
    def status(self) -> ExperienceLifecycleStatus:
        with self._condition:
            return self._status

    def migration_online_backup_into(
        self, destination: sqlite3.Connection, *, maximum_bytes: int,
        deadline_seconds: float, check_scope: Callable[[], None],
    ) -> dict[str, object]:
        # A destination error must not be misclassified by _operation() as a
        # source-corruption event that changes this live journal's lifecycle.
        with self._condition:
            if self._status != ExperienceLifecycleStatus.READY:
                raise HubRuntimeError(HUB_EXPERIENCE_NOT_RUNNING, "The live journal is not ready.")
            generation = self._startup_generation
            self._active_operations += 1
        try:
            def current_source() -> None:
                with self._condition:
                    if self._status != ExperienceLifecycleStatus.READY or self._startup_generation != generation:
                        raise RuntimeError("migration source journal lifecycle changed")
                check_scope()

            return self._database.online_backup_into(destination, maximum_bytes=maximum_bytes,
                deadline_seconds=deadline_seconds, check_scope=current_source)
        finally:
            with self._condition:
                self._active_operations -= 1
                self._condition.notify_all()

    def start(self) -> None:
        with self._condition:
            if self._status == ExperienceLifecycleStatus.READY:
                return
            if self._status in {
                ExperienceLifecycleStatus.STARTING,
                ExperienceLifecycleStatus.STOPPING,
            }:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_STOPPING,
                    "The experience journal lifecycle is already changing.",
                    retryable=True,
                )
            self._status = ExperienceLifecycleStatus.STARTING
            self._last_error_code = None

        try:
            preflight = preflight_experience_journal_database(
                self.database_path,
                busy_timeout_ms=self.config.busy_timeout_ms,
            )
            database_was_new = preflight.database_was_new
            clean_shutdown = database_was_new or self._shutdown_manifest_matches()
            self._database.start()
            self._startup_generation = self.repository.initialize(
                database_was_new=database_was_new
            )
            quick = self._database.health(table_counts=())
            if quick.get("quick_check") != "ok":
                raise HubRuntimeError(
                    HUB_EXPERIENCE_INTEGRITY_FAILED,
                    "The experience journal quick check failed.",
                )
            now = ensure_utc(self._clock())
            last_full = self.repository.last_full_integrity_at()
            last_schema = self.repository.last_full_integrity_schema()
            if self._full_integrity_due(
                now=now,
                clean_shutdown=clean_shutdown,
                last_full=last_full,
                last_schema=last_schema,
            ):
                self._run_full_integrity(now)
                last_full = now
            self._last_full_integrity_at = last_full
            self._last_high_watermark = self.repository.high_watermark()
            self.shutdown_manifest_path.unlink(missing_ok=True)
            with self._condition:
                self._status = ExperienceLifecycleStatus.READY
                self._last_shutdown = None
                self._condition.notify_all()
        except Exception as exc:
            if self._database.started:
                try:
                    self._database.stop(checkpoint=False)
                except Exception:
                    pass
            error = self._coerce_start_error(exc)
            with self._condition:
                self._last_error_code = error.code
                self._status = (
                    ExperienceLifecycleStatus.UNSUPPORTED_SCHEMA
                    if error.code == HUB_EXPERIENCE_SCHEMA_UNSUPPORTED
                    else ExperienceLifecycleStatus.REPAIR_REQUIRED
                )
                self._condition.notify_all()
            if error is exc:
                raise
            raise error from exc
        finally:
            self._database.end_startup_progress()

    def stop(
        self,
        *,
        timeout_seconds: float | None = None,
    ) -> ExperienceShutdownReceipt:
        timeout = (
            self.config.graceful_stop_timeout_seconds
            if timeout_seconds is None
            else timeout_seconds
        )
        if timeout <= 0:
            raise ValueError("stop timeout must be positive")
        with self._condition:
            if self._status == ExperienceLifecycleStatus.STOPPED:
                if self._last_shutdown is not None:
                    return self._last_shutdown
                receipt = ExperienceShutdownReceipt(
                    status=ExperienceShutdownStatus.STOPPED,
                    high_watermark=self._last_high_watermark,
                    stopped_at=ensure_utc(self._clock()),
                )
                self._last_shutdown = receipt
                return receipt
            if self._status == ExperienceLifecycleStatus.STARTING:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_STOPPING,
                    "The experience journal is still starting.",
                    retryable=True,
                )
            previous = self._status
            self._status = ExperienceLifecycleStatus.STOPPING
            deadline = time.monotonic() + timeout
            while self._active_operations:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self._status = previous
                    raise HubRuntimeError(
                        HUB_EXPERIENCE_STOP_TIMEOUT,
                        "The experience journal still has in-flight operations.",
                        retryable=True,
                        details={"active_operations": self._active_operations},
                    )
                self._condition.wait(timeout=remaining)

        high_watermark = self._last_high_watermark
        checkpoint: ExperienceCheckpointReceipt | None = None
        checkpoint_error: str | None = None
        if self._database.started:
            try:
                high_watermark = self.repository.high_watermark()
                checkpoint = self._checkpoint_without_operation(truncate=True)
                if checkpoint.status != "completed" or checkpoint.busy:
                    checkpoint_error = HUB_EXPERIENCE_DATABASE_FAILED
            except Exception as exc:
                checkpoint_error = (
                    exc.code
                    if isinstance(exc, HubRuntimeError)
                    else HUB_EXPERIENCE_DATABASE_FAILED
                )
            finally:
                try:
                    self._database.stop(checkpoint=False)
                except Exception as exc:
                    checkpoint_error = (
                        exc.code
                        if isinstance(exc, HubRuntimeError)
                        else HUB_EXPERIENCE_DATABASE_FAILED
                    )

        stopped_at = ensure_utc(self._clock())
        manifest_path: str | None = None
        manifest_error: str | None = None
        if checkpoint_error is None and previous == ExperienceLifecycleStatus.READY:
            try:
                self._write_shutdown_manifest(
                    high_watermark=high_watermark,
                    stopped_at=stopped_at,
                )
                manifest_path = str(self.shutdown_manifest_path)
            except OSError:
                manifest_error = HUB_EXPERIENCE_DATABASE_FAILED

        if checkpoint_error is not None:
            shutdown_status = ExperienceShutdownStatus.CHECKPOINT_DEGRADED
            error_code = checkpoint_error
        elif manifest_error is not None:
            shutdown_status = ExperienceShutdownStatus.MANIFEST_DEGRADED
            error_code = manifest_error
        else:
            shutdown_status = ExperienceShutdownStatus.STOPPED
            error_code = None
        receipt = ExperienceShutdownReceipt(
            status=shutdown_status,
            high_watermark=high_watermark,
            stopped_at=stopped_at,
            checkpoint=checkpoint,
            manifest_path=manifest_path,
            error_code=error_code,
        )
        with self._condition:
            self._last_high_watermark = high_watermark
            self._last_error_code = error_code
            self._last_shutdown = receipt
            self._status = ExperienceLifecycleStatus.STOPPED
            self._condition.notify_all()
        return receipt

    def append(
        self,
        request: ExperienceAppendRequest,
    ) -> ExperienceReceipt | ExperienceConflict:
        if request.producer_id == MIGRATION_PRODUCER:
            raise HubRuntimeError(HUB_EXPERIENCE_IMPORT_INVALID, "Migration append requires native coordinator authority.")
        if request.envelope.provenance != ExperienceProvenance.NATIVE:
            raise HubRuntimeError(
                HUB_EXPERIENCE_IMPORT_INVALID,
                "Use append_recovered for non-native experience provenance.",
            )
        with self._operation():
            result = self.repository.append(request)
            self._observe_append_result(result)
            return result

    def append_recovered(
        self,
        request: ExperienceAppendRequest,
    ) -> ExperienceReceipt | ExperienceConflict:
        if request.producer_id == MIGRATION_PRODUCER:
            raise HubRuntimeError(HUB_EXPERIENCE_IMPORT_INVALID, "Migration append requires native coordinator authority.")
        with self._operation():
            result = self.repository.append_recovered(request)
            self._observe_append_result(result)
            return result

    def append_batch(
        self,
        requests: Sequence[ExperienceAppendRequest],
    ) -> ExperienceBatchReceipt:
        if any(request.producer_id == MIGRATION_PRODUCER for request in requests):
            raise HubRuntimeError(HUB_EXPERIENCE_IMPORT_INVALID, "Migration append requires native coordinator authority.")
        with self._operation():
            result = self.repository.append_batch(requests)
            with self._condition:
                for receipt in result.receipts:
                    self._last_high_watermark = max(
                        self._last_high_watermark,
                        receipt.sequence,
                    )
            return result

    def migration_append_page(self, *, operation_id: str, candidate_sha256: str,
                              source_count: int, sources: Sequence[MigrationJournalSource],
                              completion: ExperienceAppendRequest | None,
                              check_authority: Callable[[], None]) -> dict[str, Any]:
        with self._operation():
            result = append_migration_page(self.repository, operation_id=operation_id,
                candidate_sha256=candidate_sha256, source_count=source_count, sources=sources,
                completion=completion, check_authority=check_authority)
            with self._condition:
                receipts = result["source_receipts"] + ([] if result["completion_receipt"] is None else [result["completion_receipt"]])
                for receipt in receipts:
                    self._last_high_watermark = max(self._last_high_watermark, receipt["sequence"])
            return result

    def migration_receipt(self, *, operation_id: str, candidate_sha256: str) -> dict[str, Any] | None:
        with self._operation():
            return migration_journal_receipt(self.repository, operation_id=operation_id, candidate_sha256=candidate_sha256)

    def get(self, entry_id: str) -> ExperienceReadItem:
        with self._operation():
            return self.repository.get(entry_id)

    def audit_archive_source(self, *, entry_id: str, sequence: int, content_hash: str) -> dict[str, Any] | None:
        with self._operation():
            return self.repository.audit_archive_source(entry_id=entry_id, sequence=sequence, content_hash=content_hash)

    def find_receipt(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> ExperienceReceipt | None:
        with self._operation():
            return self.repository.find_receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
            )

    def page(
        self,
        *,
        cursor: int = 0,
        limit: int | None = None,
    ) -> ExperiencePage:
        with self._operation():
            return self.repository.page(cursor=cursor, limit=limit)

    def page_by_correlation(
        self,
        reference: ExperienceObjectReference,
        *,
        cursor: int = 0,
        limit: int | None = None,
    ) -> ExperiencePage:
        with self._operation():
            return self.repository.page_by_correlation(
                reference,
                cursor=cursor,
                limit=limit,
            )

    def source_page(self, *, cursor: int = 0, limit: int | None = None):
        with self._operation():
            return self.repository.source_page(cursor=cursor, limit=limit)

    def read_payload_fragment(self, **request):
        with self._operation():
            return self.repository.read_payload_fragment(**request)

    def get_conflict(self, conflict_id: str) -> ExperienceConflict:
        with self._operation():
            return self.repository.get_conflict(conflict_id)

    def list_conflicts(self, *, limit: int = 100) -> tuple[ExperienceConflict, ...]:
        with self._operation():
            return self.repository.list_conflicts(limit=limit)

    def checkpoint(self, *, truncate: bool = False) -> ExperienceCheckpointReceipt:
        with self._operation():
            return self._checkpoint_without_operation(truncate=truncate)

    def snapshot_manifest(self) -> ExperienceSnapshotManifest:
        with self._operation():
            checkpoint = self._checkpoint_without_operation(truncate=False)
            stat = self.database_path.stat()
            wal_path = Path(f"{self.database_path}-wal")
            return ExperienceSnapshotManifest(
                database_path=str(self.database_path),
                schema_generation=EXPERIENCE_JOURNAL_SCHEMA_VERSION,
                high_watermark=checkpoint.high_watermark,
                database_bytes=stat.st_size,
                wal_bytes=wal_path.stat().st_size if wal_path.exists() else 0,
                checkpoint=checkpoint,
            )

    def run_full_integrity_check(self) -> bool:
        with self._operation():
            checked_at = ensure_utc(self._clock())
            try:
                self._run_full_integrity(checked_at)
            except Exception:
                with self._condition:
                    self._status = ExperienceLifecycleStatus.REPAIR_REQUIRED
                    self._last_error_code = HUB_EXPERIENCE_INTEGRITY_FAILED
                raise
            self._last_full_integrity_at = checked_at
            return True

    def health(self) -> ExperienceHealth:
        with self._condition:
            status = self._status
            last_error = self._last_error_code
            startup_generation = self._startup_generation
            high_watermark = self._last_high_watermark
            last_full = self._last_full_integrity_at
            inspect_database = (
                status == ExperienceLifecycleStatus.READY
                and self._database.started
            )
            if inspect_database:
                self._active_operations += 1
        try:
            if inspect_database or not self._database.started:
                values: dict[str, Any] = self._database.health(table_counts=())
            else:
                wal_path = Path(f"{self.database_path}-wal")
                values = {
                    "quick_check": "not_run",
                    "file_bytes": (
                        self.database_path.stat().st_size
                        if self.database_path.exists()
                        else 0
                    ),
                    "wal_bytes": wal_path.stat().st_size if wal_path.exists() else 0,
                    "last_error": None,
                }
            if inspect_database:
                try:
                    high_watermark = self.repository.high_watermark()
                    last_full = self.repository.last_full_integrity_at()
                except Exception as exc:
                    last_error = (
                        exc.code
                        if isinstance(exc, HubRuntimeError)
                        else HUB_EXPERIENCE_DATABASE_FAILED
                    )
            if last_error is None and values.get("last_error"):
                last_error = str(values["last_error"])
        finally:
            if inspect_database:
                with self._condition:
                    self._active_operations -= 1
                    self._condition.notify_all()
        return ExperienceHealth(
            status=status,
            ready=status == ExperienceLifecycleStatus.READY,
            database_path=str(self.database_path),
            schema_generation=EXPERIENCE_JOURNAL_SCHEMA_VERSION,
            high_watermark=high_watermark,
            quick_check=str(values.get("quick_check", "not_run")),
            database_bytes=int(values.get("file_bytes", 0)),
            wal_bytes=int(values.get("wal_bytes", 0)),
            last_full_integrity_at=last_full,
            last_error_code=last_error,
            startup_generation=startup_generation,
        )

    @contextmanager
    def _operation(self) -> Iterator[None]:
        with self._condition:
            if self._status == ExperienceLifecycleStatus.STOPPING:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_STOPPING,
                    "The experience journal is stopping.",
                    retryable=True,
                )
            if self._status != ExperienceLifecycleStatus.READY:
                if self._status == ExperienceLifecycleStatus.REPAIR_REQUIRED:
                    raise HubRuntimeError(
                        HUB_EXPERIENCE_REPAIR_REQUIRED,
                        "The experience journal requires repair.",
                        details={"status": self._status.value},
                    )
                if self._status == ExperienceLifecycleStatus.UNSUPPORTED_SCHEMA:
                    raise HubRuntimeError(
                        HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
                        "The experience journal schema is unsupported.",
                        details={"status": self._status.value},
                    )
                raise HubRuntimeError(
                    HUB_EXPERIENCE_NOT_RUNNING,
                    "The experience journal is not ready.",
                    retryable=self._status
                    in {
                        ExperienceLifecycleStatus.STOPPED,
                        ExperienceLifecycleStatus.STARTING,
                    },
                    details={"status": self._status.value},
                )
            self._active_operations += 1
        try:
            yield
        except sqlite3.Error as exc:
            raw_code = getattr(exc, "sqlite_errorcode", None)
            base_code = raw_code & 0xFF if isinstance(raw_code, int) else None
            if base_code in {sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED}:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_BUSY_TIMEOUT,
                    "The experience journal database remained busy.",
                    retryable=True,
                ) from exc
            if base_code in {sqlite3.SQLITE_CORRUPT, sqlite3.SQLITE_NOTADB}:
                with self._condition:
                    self._status = ExperienceLifecycleStatus.REPAIR_REQUIRED
                    self._last_error_code = HUB_EXPERIENCE_CORRUPTED
                raise HubRuntimeError(
                    HUB_EXPERIENCE_CORRUPTED,
                    "The experience journal database is corrupted.",
                ) from exc
            raise HubRuntimeError(
                HUB_EXPERIENCE_DATABASE_FAILED,
                "The experience journal database operation failed.",
                retryable=False,
            ) from exc
        finally:
            with self._condition:
                self._active_operations -= 1
                self._condition.notify_all()

    def _checkpoint_without_operation(
        self,
        *,
        truncate: bool,
    ) -> ExperienceCheckpointReceipt:
        result = self._database.checkpoint(truncate=truncate)
        return ExperienceCheckpointReceipt(
            status=str(result["status"]),
            mode=str(result.get("mode", "truncate" if truncate else "passive")),
            high_watermark=self.repository.high_watermark(),
            busy=int(result.get("busy", 0)),
            log_frames=int(result.get("log_frames", 0)),
            checkpointed_frames=int(result.get("checkpointed_frames", 0)),
            completed_at=ensure_utc(self._clock()),
        )

    def _run_full_integrity(self, checked_at: datetime) -> None:
        result = self._database.inspect_file_integrity()
        if result != "ok":
            raise HubRuntimeError(
                HUB_EXPERIENCE_INTEGRITY_FAILED,
                "The experience journal full integrity check failed.",
                details={"integrity": result},
            )
        self.repository.record_full_integrity(checked_at)

    def _full_integrity_due(
        self,
        *,
        now: datetime,
        clean_shutdown: bool,
        last_full: datetime | None,
        last_schema: int | None,
    ) -> bool:
        if not clean_shutdown or last_full is None:
            return True
        if last_schema != EXPERIENCE_JOURNAL_SCHEMA_VERSION:
            return True
        if now < last_full:
            return True
        interval = self.config.full_integrity_interval_seconds
        return interval == 0 or now - last_full >= timedelta(seconds=interval)

    def _observe_append_result(
        self,
        result: ExperienceReceipt | ExperienceConflict,
    ) -> None:
        if isinstance(result, ExperienceReceipt):
            with self._condition:
                self._last_high_watermark = max(
                    self._last_high_watermark,
                    result.sequence,
                )

    def _coerce_start_error(self, exc: Exception) -> HubRuntimeError:
        if isinstance(exc, HubRuntimeError):
            return exc
        return HubRuntimeError(
            HUB_EXPERIENCE_DATABASE_FAILED,
            "The experience journal could not start.",
        )

    def _shutdown_manifest_matches(self) -> bool:
        if not self.shutdown_manifest_path.exists() or not self.database_path.exists():
            return False
        try:
            value = json.loads(
                self.shutdown_manifest_path.read_text(encoding="utf-8")
            )
            stat = self.database_path.stat()
            return (
                value.get("manifest_version") == _SHUTDOWN_MANIFEST_VERSION
                and value.get("database_path") == str(self.database_path)
                and int(value.get("database_bytes", -1)) == stat.st_size
                and int(value.get("database_mtime_ns", -1)) == stat.st_mtime_ns
                and int(value.get("schema_generation", -1))
                == EXPERIENCE_JOURNAL_SCHEMA_VERSION
            )
        except (OSError, ValueError, TypeError, json.JSONDecodeError):
            return False

    def _write_shutdown_manifest(
        self,
        *,
        high_watermark: int,
        stopped_at: datetime,
    ) -> None:
        stat = self.database_path.stat()
        payload = {
            "manifest_version": _SHUTDOWN_MANIFEST_VERSION,
            "database_path": str(self.database_path),
            "database_bytes": stat.st_size,
            "database_mtime_ns": stat.st_mtime_ns,
            "schema_generation": EXPERIENCE_JOURNAL_SCHEMA_VERSION,
            "high_watermark": high_watermark,
            "stopped_at": stopped_at.isoformat(),
        }
        self.shutdown_manifest_path.parent.mkdir(parents=True, exist_ok=True)
        temporary = self.shutdown_manifest_path.with_name(
            f".{self.shutdown_manifest_path.name}.{uuid4().hex}.tmp"
        )
        try:
            with temporary.open("w", encoding="utf-8", newline="\n") as handle:
                json.dump(
                    payload,
                    handle,
                    ensure_ascii=False,
                    allow_nan=False,
                    sort_keys=True,
                    separators=(",", ":"),
                )
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, self.shutdown_manifest_path)
        finally:
            temporary.unlink(missing_ok=True)
