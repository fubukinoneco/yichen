from __future__ import annotations

import threading
import time

from core.beichen_hub import (
    LLMCoreHealthMaintenance,
    LLMCoreMaintenanceConfig,
)


def healthy() -> dict:
    return {
        "status": "running",
        "consumer_alive": True,
        "core": {"status": "healthy"},
    }


def degraded() -> dict:
    return {
        "status": "degraded",
        "consumer_alive": True,
        "core": {"status": "degraded"},
    }


class FakeGateway:
    def __init__(self, health_values) -> None:
        self.health_values = list(health_values)
        self.reload_calls = 0
        self.restart_calls = 0

    def health(self):
        if len(self.health_values) > 1:
            return self.health_values.pop(0)
        return self.health_values[0]

    def reload_repair(self):
        self.reload_calls += 1
        return {"action": "reload_repair", "status": "completed"}

    def full_restart(self, *, require_idle=False):
        assert require_idle
        self.restart_calls += 1
        return {"action": "full_restart", "status": "completed"}


def maintenance(gateway) -> LLMCoreHealthMaintenance:
    return LLMCoreHealthMaintenance(
        gateway,
        config=LLMCoreMaintenanceConfig(
            heartbeat_interval_seconds=60,
            repair_recheck_seconds=0.001,
        ),
    )


def test_healthy_maintenance_skips_repair() -> None:
    gateway = FakeGateway([healthy()])
    result = maintenance(gateway).run_once()
    assert result["action"] == "none"
    assert gateway.reload_calls == 0
    assert gateway.restart_calls == 0


def test_maintenance_reload_then_full_restart() -> None:
    recovered = FakeGateway([degraded(), healthy()])
    result = maintenance(recovered).run_once()
    assert result["action"] == "reload_repair"
    assert recovered.reload_calls == 1
    assert recovered.restart_calls == 0

    restarted = FakeGateway([degraded(), degraded(), healthy()])
    result = maintenance(restarted).run_once()
    assert result["action"] == "full_restart"
    assert restarted.reload_calls == 1
    assert restarted.restart_calls == 1


def test_maintenance_reports_deferred_restart_without_claiming_recovery() -> None:
    class Gateway(FakeGateway):
        def full_restart(self, *, require_idle=False):
            assert require_idle
            self.restart_calls += 1
            return {"action": "full_restart", "status": "deferred_inflight", "active_tasks": 1}

    gateway = Gateway([degraded(), degraded()])
    result = maintenance(gateway).run_once()
    assert result["status"] == "deferred_inflight" and result["action"] == "none"
    assert result["repair_result"]["active_tasks"] == 1
    assert gateway.reload_calls == gateway.restart_calls == 1


def test_stop_start_waits_for_blocked_worker_before_restarting() -> None:
    worker = LLMCoreHealthMaintenance(
        FakeGateway([healthy()]),
        config=LLMCoreMaintenanceConfig(
            heartbeat_interval_seconds=0.001,
            repair_recheck_seconds=0.001,
        ),
    )
    entered = threading.Event()
    release = threading.Event()
    lock = threading.Lock()
    active = 0
    max_active = 0
    calls = 0

    def blocking_run_once(
        *,
        _stop_event: threading.Event | None = None,
    ) -> dict:
        nonlocal active, max_active, calls
        del _stop_event
        with lock:
            calls += 1
            active += 1
            max_active = max(max_active, active)
            first_call = calls == 1
        entered.set()
        try:
            if first_call:
                release.wait()
            return {"status": "healthy"}
        finally:
            with lock:
                active -= 1

    worker.run_once = blocking_run_once  # type: ignore[method-assign]
    callbacks = {
        "submit_event": lambda event: None,
        "get_run": lambda run_id: None,
    }
    try:
        worker.start(**callbacks)
        assert entered.wait(timeout=2)
        old_thread = worker._thread

        worker.stop()
        assert worker.health()["thread_alive"] is True
        assert worker._thread is old_thread

        worker.start(**callbacks)
        assert worker._thread is old_thread
        time.sleep(0.05)
        assert max_active == 1

        release.set()
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            with lock:
                restarted = calls >= 2
            if restarted and worker.health()["thread_alive"]:
                break
            time.sleep(0.005)
        assert calls >= 2
        assert worker.health()["thread_alive"] is True
        assert worker._thread is not old_thread
        assert max_active == 1
    finally:
        release.set()
        worker.stop()
