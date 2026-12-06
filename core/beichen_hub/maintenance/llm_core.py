from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from typing import Any, Protocol

from ..contracts import HubRunState, InboundEvent, RunId, SubmissionResult
from .config import (
    LLMCoreMaintenanceConfig,
    LLMCoreMaintenanceConfigStore,
)


class GatewayMaintenanceTarget(Protocol):
    def health(self) -> Mapping[str, Any]:
        ...

    def reload_repair(self) -> dict[str, Any]:
        ...

    def full_restart(self, *, require_idle: bool = False) -> dict[str, Any]:
        ...


class MaintenanceRecorder(Protocol):
    def record_process_event(self, payload: dict[str, Any]) -> None:
        ...

    def record_error(
        self,
        *,
        name: str,
        source_component: str,
        payload: Any,
    ) -> None:
        ...


class LLMCoreHealthMaintenance:
    component_name = "llm_core_health_maintenance"

    def __init__(
        self,
        gateway: GatewayMaintenanceTarget,
        *,
        config: LLMCoreMaintenanceConfig | None = None,
        config_dir: str | None = None,
        recorder: MaintenanceRecorder | None = None,
    ) -> None:
        self.config = (
            config or LLMCoreMaintenanceConfigStore(config_dir).load()
        )
        self._gateway = gateway
        self._recorder = recorder
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._restart_watcher: threading.Thread | None = None
        self._pending_start: tuple[
            Callable[[InboundEvent], SubmissionResult],
            Callable[[RunId], HubRunState],
        ] | None = None
        self._last_status = "not_run"
        self._last_error_code: str | None = None
        self._last_reload_result: dict[str, Any] | None = None
        self._last_restart_result: dict[str, Any] | None = None
        self._checks = 0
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
                self._last_status = "disabled"
                return
            if self._thread is not None and self._thread.is_alive():
                if self._stop.is_set():
                    self._pending_start = (submit_event, get_run)
                    watcher = self._restart_watcher
                    if watcher is None or not watcher.is_alive():
                        watcher = threading.Thread(
                            target=self._restart_after_stop,
                            args=(self._thread,),
                            name="beichen-llm-core-maintenance-restart",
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
                name="beichen-llm-core-maintenance",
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

    def run_once(
        self,
        *,
        _stop_event: threading.Event | None = None,
    ) -> dict[str, Any]:
        with self._lock:
            self._checks += 1
        initial = dict(self._gateway.health())
        if self._is_healthy(initial):
            result = {
                "status": "healthy",
                "action": "none",
                "gateway_status": initial.get("status"),
            }
            self._set_result(result)
            self._record("llm_core.heartbeat.healthy", result)
            return result

        try:
            reload_result = self._gateway.reload_repair()
            with self._lock:
                self._last_reload_result = self._summary(reload_result)
            self._record(
                "llm_core.maintenance.reload_repair",
                self._summary(reload_result),
            )
        except Exception as exc:
            self._record_error("reload_repair", exc)
            reload_result = {
                "status": "failed",
                "error_code": getattr(exc, "code", type(exc).__name__),
            }
        if reload_result.get("status") == "deferred_inflight":
            return self._deferred(reload_result)

        stop_event = _stop_event or self._stop
        if stop_event.wait(self.config.repair_recheck_seconds):
            result = {
                "status": "stopped",
                "action": "reload_repair",
            }
            self._set_result(result)
            return result

        after_reload = dict(self._gateway.health())
        if self._is_healthy(after_reload):
            result = {
                "status": "recovered",
                "action": "reload_repair",
                "reload_result": self._summary(reload_result),
            }
            self._set_result(result)
            self._record("llm_core.maintenance.recovered", result)
            return result

        try:
            restart_result = self._gateway.full_restart(require_idle=True)
            with self._lock:
                self._last_restart_result = self._summary(restart_result)
            if restart_result.get("status") == "deferred_inflight":
                return self._deferred(restart_result)
            final_health = dict(self._gateway.health())
            result = {
                "status": (
                    "recovered"
                    if self._is_healthy(final_health)
                    else "failed"
                ),
                "action": "full_restart",
                "restart_result": self._summary(restart_result),
            }
            self._set_result(result)
            self._record("llm_core.maintenance.full_restart", result)
            return result
        except Exception as exc:
            self._record_error("full_restart", exc)
            result = {
                "status": "failed",
                "action": "full_restart",
                "error_code": getattr(exc, "code", type(exc).__name__),
            }
            self._set_result(result)
            return result

    def _deferred(self, repair_result: Mapping[str, Any]) -> dict[str, Any]:
        result = {
            "status": "deferred_inflight",
            "action": "none",
            "repair_result": self._summary(repair_result),
        }
        self._set_result(result)
        return result

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            thread = self._thread
            return {
                "status": self._last_status,
                "enabled": self.config.enabled,
                "thread_alive": bool(thread and thread.is_alive()),
                "checks": self._checks,
                "heartbeat_interval_seconds": (
                    self.config.heartbeat_interval_seconds
                ),
                "repair_recheck_seconds": (
                    self.config.repair_recheck_seconds
                ),
                "last_error_code": self._last_error_code,
                "last_reload_repair": self._last_reload_result,
                "last_full_restart": self._last_restart_result,
            }

    def _loop(self, stop_event: threading.Event) -> None:
        while not stop_event.wait(
            self.config.heartbeat_interval_seconds
        ):
            try:
                self.run_once(_stop_event=stop_event)
            except Exception as exc:
                self._record_error("heartbeat", exc)
                self._notify_result(
                    False,
                    {
                        "status": "failed",
                        "error_code": getattr(exc, "code", type(exc).__name__),
                    },
                )

    @staticmethod
    def _is_healthy(health: Mapping[str, Any]) -> bool:
        core = health.get("core")
        return (
            health.get("status") == "running"
            and health.get("consumer_alive") is True
            and isinstance(core, Mapping)
            and core.get("status") == "healthy"
        )

    def _set_result(self, result: Mapping[str, Any]) -> None:
        with self._lock:
            self._last_status = str(result["status"])
            self._last_error_code = (
                str(result["error_code"])
                if result.get("error_code") is not None
                else None
            )
        status = str(result["status"])
        if status != "stopped":
            self._notify_result(status in {"healthy", "recovered"}, result)

    def _notify_result(self, success: bool, result: Mapping[str, Any]) -> None:
        observer = self._result_observer
        if observer is None:
            return
        try:
            observer(success, result)
        except Exception:
            pass

    def _record(self, event: str, payload: Mapping[str, Any]) -> None:
        if self._recorder is not None:
            self._recorder.record_process_event(
                {
                    "event": event,
                    "component": self.component_name,
                    **dict(payload),
                }
            )

    def _record_error(self, action: str, exc: Exception) -> None:
        code = getattr(exc, "code", type(exc).__name__)
        with self._lock:
            self._last_error_code = str(code)
        if self._recorder is not None:
            self._recorder.record_error(
                name=f"llm_core.maintenance.{action}_failed",
                source_component=self.component_name,
                payload={
                    "error_code": code,
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                },
            )

    @staticmethod
    def _summary(value: Mapping[str, Any]) -> dict[str, Any]:
        allowed = {
            "action",
            "status",
            "restored_tasks",
            "discarded_tasks",
            "generation",
            "active_tasks",
        }
        return {key: value[key] for key in allowed if key in value}
