from __future__ import annotations

from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .config import ResponsibilityConfig
from .contracts import ResponsibilityHealth, ResponsibilityRecoverySnapshot
from .repository import SQLiteResponsibilityRepository


class ResponsibilityService(SQLiteResponsibilityRepository):
    """Runtime-state port for durable responsibilities and their budgets."""

    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
        config: ResponsibilityConfig,
    ) -> None:
        super().__init__(database, codec, config)
        self._started = False
        self._recovery: ResponsibilityRecoverySnapshot | None = None
        self._last_error: str | None = None

    @property
    def recovery(self) -> ResponsibilityRecoverySnapshot | None:
        return self._recovery

    def replace_config(self, config: ResponsibilityConfig) -> None:
        super().replace_config(config)

    def start(self) -> ResponsibilityRecoverySnapshot:
        if self._started and self._recovery is not None:
            return self._recovery
        try:
            self.prepare_legacy_progress_baselines()
            self._recovery = self.recover_incomplete()
            self._last_error = None
            self._started = True
            return self._recovery
        except Exception as exc:
            self._last_error = f"{type(exc).__name__}: {exc}"
            self._started = False
            raise

    def stop(self) -> None:
        self._started = False

    def health(self) -> ResponsibilityHealth:
        if not self._started:
            return ResponsibilityHealth(
                status="stopped",
                recovery=self._recovery,
                last_error=self._last_error,
            )
        recovery = self._recovery
        degraded = recovery is not None and any(
            (
                recovery.active_run_mismatches,
                recovery.uncertain_reservations,
                recovery.budget_overrun_accounts,
                recovery.damaged_budget_records,
                recovery.damaged,
            )
        )
        return ResponsibilityHealth(
            status="degraded" if degraded else "healthy",
            recovery=recovery,
            last_error=self._last_error,
        )


__all__ = ["ResponsibilityService"]
