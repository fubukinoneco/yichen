from __future__ import annotations

import threading
from collections.abc import Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any

from ..bootstrap_contracts import BootstrapProgressSink
from ..contracts import TraceRecord
from .config import XingshiConfig, XingshiConfigStore
from .notebook_v3 import SQLiteNotebookV3Repository
from .recorder import XingshiRecorder

if TYPE_CHECKING:
    from ..runtime_evidence import RuntimeEvidenceService


class XingshiGraphService:
    """Own the live Notebook while consuming M01-owned runtime evidence."""

    component_name = "xingshi_graph"

    def __init__(
        self,
        *,
        evidence_service: RuntimeEvidenceService,
        config: XingshiConfig | None = None,
        config_dir: str | Path | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self.config = config or XingshiConfigStore(config_dir).load()
        self._evidence = evidence_service
        data_directory = XingshiConfigStore.resolve_data_directory(self.config)
        self.notebook_v3_repository = SQLiteNotebookV3Repository(
            data_directory / self.config.notebook_database,
            busy_timeout_ms=self.config.busy_timeout_ms,
        )

        # Runtime consumers record through Xingshi, but M01 owns every trace store.
        self.trace_repository = evidence_service.trace_repository
        self.prompt_snapshots = evidence_service.prompt_snapshots
        self.system_event_journal = evidence_service.system_event_journal
        self.recorder = XingshiRecorder(self.trace_repository)

        self._lock = threading.RLock()
        self._started = False
        self._bootstrap_progress: BootstrapProgressSink | None = None

    def bind_bootstrap_progress(self, progress: BootstrapProgressSink) -> None:
        with self._lock:
            if self._started or self.notebook_v3_repository.database.started:
                raise RuntimeError("xingshi bootstrap progress must bind before start")
            self._bootstrap_progress = progress
            self.notebook_v3_repository.database.bind_integrity_progress(
                self._report_integrity_progress
            )
            self.notebook_v3_repository.database.bind_startup_progress(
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
            "xingshi.integrity.progress",
            detail={"database": schema_name},
        )

    def _report_startup_progress(self, schema_name: str) -> None:
        self._advance_bootstrap(
            "xingshi.sqlite.progress",
            detail={"database": schema_name},
        )

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            if not self._evidence.started:
                raise RuntimeError("module01 runtime evidence must start before Xingshi")
            self._advance_bootstrap("xingshi.notebook.starting")
            try:
                self.notebook_v3_repository.start()
                self._started = True
                self._advance_bootstrap("xingshi.notebook.ready")
                self._advance_bootstrap("xingshi.ready")
            except Exception:
                self.notebook_v3_repository.stop()
                raise
            finally:
                self.notebook_v3_repository.database.end_startup_progress()

    def stop(self) -> None:
        with self._lock:
            if not self._started:
                return
            try:
                self.notebook_v3_repository.stop()
            finally:
                self._started = False

    @property
    def notebook_available(self) -> bool:
        """Cheap lifecycle state for normal request routing.

        Full SQLite integrity diagnostics remain available through ``health``;
        they are deliberately not part of prompt or capability assembly.
        """

        with self._lock:
            return (
                self._started
                and self.notebook_v3_repository.available
            )

    def health(self) -> Mapping[str, Any]:
        notebook = self.notebook_v3_repository.health()
        evidence = self._evidence.health()
        with self._lock:
            started = self._started
        if not started:
            status = "stopped"
        elif notebook["status"] == "healthy" and evidence["status"] == "healthy":
            status = "healthy"
        else:
            status = "degraded"
        return {
            "status": status,
            "notebook": notebook,
            "trace": self.trace_repository.health(),
            "system_event_journal": self.system_event_journal.health(),
            "runtime_evidence": evidence,
            "recorder": self.recorder.health(),
            "storage_roles": {
                "active_notebook": {
                    "backend": "sqlite",
                    "path": str(self.notebook_v3_repository.path),
                    "status": notebook["status"],
                },
                "runtime_evidence": {
                    "owner": self._evidence.component_name,
                    "status": evidence["status"],
                },
                "formal_cognition": {
                    "backend": "postgresql",
                    "owned_here": False,
                },
            },
        }

    def checkpoint(self, *, truncate: bool = False) -> dict[str, Any]:
        return {
            "notebook": self.notebook_v3_repository.database.checkpoint(
                truncate=truncate
            )
        }

    def latest_trace(self, *, limit: int = 100) -> tuple[TraceRecord, ...]:
        return self._evidence.latest_trace(limit=limit)

    def trace_for_run(
        self,
        run_id: str,
        *,
        limit: int = 100,
    ) -> tuple[TraceRecord, ...]:
        return self._evidence.trace_for_run(run_id, limit=limit)

    def get_trace(self, trace_record_id: str) -> TraceRecord:
        return self._evidence.get_trace(trace_record_id)

    def diagnostic_trace_page_for_run(self, run_id: str, *, scope: list[str],
                                      category: str, cursor: str | None) -> dict[str, Any]:
        return self.trace_repository.diagnostic_page_for_run(run_id, scope=scope,
            category=category, cursor=cursor)

    def latest_system_events(
        self,
        *,
        limit: int = 100,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        return self._evidence.latest_system_events(limit=limit, offset=offset)

    def read_system_event(self, event_ref: str) -> dict[str, Any]:
        return self._evidence.read_system_event(event_ref)
