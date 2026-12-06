"""Module 01 runtime evidence and shared system-log ownership.

The durable full trace is the authoritative record for pure runtime facts.  A
short-lived system-event journal is only its bounded diagnostic projection.
Neither store is Module 02 memory or a Xingshi business table.
"""

from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any

from .bootstrap_contracts import BootstrapProgressSink
from .contracts import TraceRecord
from .system_event_journal import SystemEventJournal
from .xingshi_graph.codec import PayloadCodec
from .xingshi_graph.config import XingshiConfig, XingshiConfigStore
from .xingshi_graph.prompt_snapshot_repository import SQLitePromptSnapshotRepository
from .xingshi_graph.schema import TRACE_MIGRATIONS, TRACE_SCHEMA, TRACE_SCHEMA_VERSION
from .xingshi_graph.sqlite_database import SQLiteDatabase
from .xingshi_graph.trace_repository import SQLiteTraceRepository


class RuntimeEvidenceService:
    """Own the M01 full trace and its bounded operational-event mirror.

    This service deliberately owns no formal Xingshi tables.  Pure trace,
    lease, retry, telemetry, and failure records stay at this shared runtime
    boundary instead of being reclassified as Beichen memory.
    """

    component_name = "module01_runtime_evidence"

    def __init__(
        self,
        *,
        config: XingshiConfig | None = None,
        config_dir: str | Path | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self.config = config or XingshiConfigStore(config_dir).load()
        data_directory = XingshiConfigStore.resolve_data_directory(self.config)
        codec = PayloadCodec(self.config.compression_threshold_bytes)
        self.system_event_journal = SystemEventJournal(
            data_directory / self.config.system_event_directory / "support",
            read_legacy_parent=True,
        )
        self.trace_database = SQLiteDatabase(
            data_directory / self.config.trace_database,
            schema_name="full_trace",
            supported_schema_version=TRACE_SCHEMA_VERSION,
            schema_sql=TRACE_SCHEMA,
            busy_timeout_ms=self.config.busy_timeout_ms,
            migrations=TRACE_MIGRATIONS,
        )
        self.trace_repository = SQLiteTraceRepository(
            self.trace_database,
            codec,
            self.system_event_journal,
        )
        self.prompt_snapshots = SQLitePromptSnapshotRepository(
            self.trace_database,
            codec,
            self.trace_repository,
        )
        self._lock = threading.RLock()
        self._started = False
        self._trace_recovery: dict[str, Any] | None = None
        self._bootstrap_progress: BootstrapProgressSink | None = None

    @property
    def started(self) -> bool:
        with self._lock:
            return self._started

    def bind_bootstrap_progress(self, progress: BootstrapProgressSink) -> None:
        with self._lock:
            if self._started or self.trace_database.started:
                raise RuntimeError(
                    "runtime evidence progress must bind before start"
                )
            self._bootstrap_progress = progress
            self.trace_database.bind_integrity_progress(
                self._report_integrity_progress
            )
            self.trace_database.bind_startup_progress(
                self._report_startup_progress
            )

    def _advance_bootstrap(
        self,
        stage: str,
        *,
        detail: dict[str, str | int | bool | None] | None = None,
    ) -> None:
        if self._bootstrap_progress is not None:
            self._bootstrap_progress.advance(
                stage,
                component=self.component_name,
                detail=detail,
            )

    def _report_integrity_progress(self, schema_name: str) -> None:
        self._advance_bootstrap(
            "module01.evidence.integrity.progress",
            detail={"database": schema_name},
        )

    def _report_startup_progress(self, schema_name: str) -> None:
        self._advance_bootstrap(
            "module01.evidence.sqlite.progress",
            detail={"database": schema_name},
        )

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self._trace_recovery = None
            try:
                self._advance_bootstrap("module01.evidence.mirror.starting")
                self.system_event_journal.start()
                self._advance_bootstrap("module01.evidence.mirror.ready")
                self._advance_bootstrap("module01.evidence.trace.integrity_checking")
                trace_integrity = self.trace_database.inspect_file_integrity()
                self._advance_bootstrap(
                    "module01.evidence.trace.integrity_checked",
                    detail={"result": trace_integrity},
                )
                if trace_integrity == "failed":
                    quarantine = self.trace_database.quarantine_corrupt_file()
                    self._trace_recovery = {
                        "event": "trace_database_quarantined",
                        "recovery_mode": "independent_trace_recreate",
                        "quarantine_ref": str(quarantine),
                        "memory_preserved": True,
                        "memory_replay_preserved": True,
                        "owner": self.component_name,
                    }
                self.trace_database.start()
                try:
                    self.prompt_snapshots.cleanup(
                        retention_days=self.config.prompt_snapshot_retention_days,
                    )
                except Exception as exc:
                    self.system_event_journal.record_operational_event(
                        name="runtime_evidence.retention_failed", severity="error",
                        source_component=self.component_name,
                        payload={"exception_type": type(exc).__name__})
                self._advance_bootstrap("module01.evidence.trace.ready")
                self.system_event_journal.record_operational_event(
                    name="runtime_evidence.started", severity="info",
                    source_component=self.component_name, payload={"status": "ready"},
                )
                if self._trace_recovery is not None:
                    self.system_event_journal.record_operational_event(
                        name="trace_database_quarantined",
                        severity="warning",
                        source_component=self.component_name,
                        payload=dict(self._trace_recovery),
                    )
                self._started = True
            except Exception:
                try:
                    self.trace_database.stop()
                finally:
                    self.system_event_journal.stop()
                self._started = False
                raise
            finally:
                self.trace_database.end_startup_progress()

    def stop(self) -> None:
        with self._lock:
            if (
                not self._started
                and not self.trace_database.started
                and self.system_event_journal.health()["status"] == "stopped"
            ):
                return
            database_error: Exception | None = None
            try:
                self.trace_database.stop()
            except Exception as exc:
                database_error = exc
            finally:
                self.system_event_journal.stop()
                self._started = False
            if database_error is not None:
                raise database_error

    def health(self) -> Mapping[str, Any]:
        trace = self.trace_repository.health()
        mirror = self.system_event_journal.health()
        with self._lock:
            started = self._started
            recovery = (
                dict(self._trace_recovery)
                if self._trace_recovery is not None
                else None
            )
        if not started:
            status = "stopped"
        elif trace["status"] == "healthy" and mirror["status"] == "healthy":
            status = "healthy"
        else:
            status = "degraded"
        return {
            "status": status,
            "owner": self.component_name,
            "trace": trace,
            "trace_recovery": recovery,
            "system_event_journal": mirror,
            "storage_roles": {
                "m01_full_trace": {
                    "backend": "sqlite",
                    "path": str(self.trace_database.path),
                    "retention": "full_runtime_evidence",
                    "status": trace["status"],
                },
                "m01_system_event_journal_7d": {
                    "backend": "jsonl",
                    "path": str(self.system_event_journal.directory),
                    "retention_hours": 168,
                    "retention_days": 7,
                    "status": mirror["status"],
                },
                "prompt_snapshots": {
                    "retention_days": self.config.prompt_snapshot_retention_days,
                    "cleanup_boundary": "complete_utc_days",
                    "status": trace["status"],
                },
                "shared_system_logging": {
                    "owner": self.component_name,
                    "module2_table": False,
                    "durable_role": "m01_full_trace",
                    "diagnostic_projection_role": (
                        "m01_system_event_journal_7d"
                    ),
                    "status": status,
                },
            },
        }

    def checkpoint(self, *, truncate: bool = False) -> dict[str, Any]:
        return {
            "trace": self.trace_database.checkpoint(truncate=truncate),
        }

    def latest_trace(self, *, limit: int = 100) -> tuple[TraceRecord, ...]:
        return self.trace_repository.latest(limit=limit)

    def trace_for_run(
        self,
        run_id: str,
        *,
        limit: int = 100,
    ) -> tuple[TraceRecord, ...]:
        return self.trace_repository.latest_for_run(run_id, limit=limit)

    def get_trace(self, trace_record_id: str) -> TraceRecord:
        return self.trace_repository.get(trace_record_id)

    def latest_system_events(
        self,
        *,
        limit: int = 100,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        return self.system_event_journal.latest(limit=limit, offset=offset)

    def read_system_event(self, event_ref: str) -> dict[str, Any]:
        return self.system_event_journal.read(event_ref)

    def query_system_events(
        self, *, limit: int = 20, cursor: str | None = None,
        filters: dict[str, str] | None = None, after_event_ref: str | None = None,
    ) -> dict[str, Any]:
        return self.system_event_journal.query(
            limit=limit, cursor=cursor, filters=filters, after_event_ref=after_event_ref,
        )

    def system_event_page(self, *, limit: int = 20, offset: int = 0) -> dict[str, Any]:
        return self.system_event_journal.page(limit=limit, offset=offset)

    def record_operational_event(
        self,
        *,
        name: str,
        severity: str,
        source_component: str,
        payload: dict[str, Any],
    ) -> None:
        self.system_event_journal.record_operational_event(
            name=name,
            severity=severity,
            source_component=source_component,
            payload=payload,
        )

    def record_core_observation(self, payload: dict[str, Any]) -> None:
        self.system_event_journal.record_core_observation(payload)

    @property
    def debug_enabled(self) -> bool:
        return self.system_event_journal.debug_enabled

    def set_debug_enabled(self, enabled: bool) -> None:
        self.system_event_journal.set_debug_enabled(enabled)

    def record_debug_event(self, *, name: str, source_component: str,
                           payload: dict[str, Any] | Callable[[], dict[str, Any]],
                           severity: str = "info") -> bool:
        return self.system_event_journal.record_debug_event(name=name,
            source_component=source_component, payload=payload, severity=severity)
