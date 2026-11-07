from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from ..contracts import HubRunState, InboundEvent, RunId, SubmissionResult


@dataclass(frozen=True, slots=True)
class ModuleHealthMaintenanceConfig:
    enabled: bool = True
    heartbeat_interval_seconds: float = 1800.0
    repair_enabled: bool = True


@dataclass(frozen=True, slots=True)
class ModuleHealthTarget:
    module_id: str
    display_name: str
    health: Callable[[], Mapping[str, Any]]
    repair: Callable[[], Mapping[str, Any]] | None = None
    optional: bool = False


class ModuleHealthMaintenance:
    component_name = "module_health_maintenance"

    def __init__(
        self,
        targets: Callable[[], tuple[ModuleHealthTarget, ...]],
        *,
        config: ModuleHealthMaintenanceConfig | None = None,
        recorder: Any | None = None,
    ) -> None:
        self.config = config or ModuleHealthMaintenanceConfig()
        self._targets = targets
        self._recorder = recorder
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._restart_watcher: threading.Thread | None = None
        self._pending_start: tuple[
            Callable[[InboundEvent], SubmissionResult],
            Callable[[RunId], HubRunState],
        ] | None = None
        self._checks = 0
        self._last_result: dict[str, Any] | None = None
        self._result_observer: Callable[[bool, Mapping[str, Any]], None] | None = None

    def bind_result_observer(
        self,
        observer: Callable[[bool, Mapping[str, Any]], None] | None,
    ) -> None:
        self._result_observer = observer

    def start(
        self,
        *,
        submit_event: Callable[[InboundEvent], SubmissionResult],
        get_run: Callable[[RunId], HubRunState],
    ) -> None:
        with self._lock:
            if not self.config.enabled:
                return
            if self._thread is not None and self._thread.is_alive():
                if self._stop.is_set():
                    self._pending_start = (submit_event, get_run)
                    watcher = self._restart_watcher
                    if watcher is None or not watcher.is_alive():
                        watcher = threading.Thread(
                            target=self._restart_after_stop,
                            args=(self._thread,),
                            name="beichen-module-health-maintenance-restart",
                            daemon=True,
                        )
                        self._restart_watcher = watcher
                        watcher.start()
                return
            self._pending_start = None
            self._restart_watcher = None
            self._stop = threading.Event()
            self._thread = threading.Thread(
                target=self._loop,
                args=(self._stop,),
                name="beichen-module-health-maintenance",
                daemon=True,
            )
            self._thread.start()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
            self._pending_start = None
        if thread is not None:
            thread.join(
                timeout=max(
                    1.0,
                    min(self.config.heartbeat_interval_seconds, 5.0),
                )
            )
        with self._lock:
            if thread is None or not thread.is_alive():
                self._thread = None

    def _restart_after_stop(self, old_thread: threading.Thread) -> None:
        old_thread.join()
        with self._lock:
            if self._thread is not old_thread:
                return
            pending = self._pending_start
            self._pending_start = None
            self._restart_watcher = None
            self._thread = None
        if pending is not None:
            self.start(submit_event=pending[0], get_run=pending[1])

    def run_once(self) -> dict[str, Any]:
        modules: list[dict[str, Any]] = []
        for target in self._targets():
            module_result = self._check_target(target)
            modules.append(module_result)
        result = {
            "status": (
                "healthy"
                if all(item["healthy"] for item in modules)
                else "degraded"
            ),
            "checks": self._checks + 1,
            "modules": modules,
        }
        with self._lock:
            self._checks += 1
            self._last_result = result
        self._record("module_health.heartbeat", result)
        self._notify_result(result["status"] == "healthy", result)
        return result

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": (
                    "running"
                    if thread is not None and thread.is_alive()
                    else "disabled"
                    if not self.config.enabled
                    else "stopped"
                ),
                "thread_alive": bool(thread and thread.is_alive()),
                "heartbeat_interval_seconds": (
                    self.config.heartbeat_interval_seconds
                ),
                "repair_enabled": self.config.repair_enabled,
                "checks": self._checks,
                "last_result": self._last_result,
            }

    def _loop(self, stop_event: threading.Event) -> None:
        while not stop_event.wait(self.config.heartbeat_interval_seconds):
            try:
                self.run_once()
            except Exception as exc:
                self._notify_result(
                    False,
                    {"status": "failed", "error": type(exc).__name__},
                )

    def _check_target(self, target: ModuleHealthTarget) -> dict[str, Any]:
        try:
            health = dict(target.health())
            healthy = self._is_healthy(health)
            if target.optional and str(health.get("status", "")).lower() in {
                "stopped",
                "disabled",
            }:
                healthy = True
            repair_result: Mapping[str, Any] | None = None
            if (
                not healthy
                and self.config.repair_enabled
                and target.repair is not None
            ):
                repair_result = target.repair()
                health = dict(target.health())
                healthy = self._is_healthy(health)
            return {
                "module_id": target.module_id,
                "display_name": target.display_name,
                "healthy": healthy,
                "status": str(health.get("status", "unknown")),
                "repair_supported": target.repair is not None,
                "optional": target.optional,
                "repair_result": dict(repair_result)
                if repair_result is not None
                else None,
            }
        except Exception as exc:
            return {
                "module_id": target.module_id,
                "display_name": target.display_name,
                "healthy": False,
                "status": "failed",
                "repair_supported": target.repair is not None,
                "optional": target.optional,
                "error": type(exc).__name__,
            }

    @staticmethod
    def _is_healthy(health: Mapping[str, Any]) -> bool:
        status = str(health.get("status", "")).lower()
        return status in {"healthy", "running"}

    def _record(self, event: str, payload: Mapping[str, Any]) -> None:
        if self._recorder is not None:
            self._recorder.record_process_event(
                {
                    "event": event,
                    "component": self.component_name,
                    **dict(payload),
                }
            )

    def _notify_result(self, success: bool, result: Mapping[str, Any]) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass
