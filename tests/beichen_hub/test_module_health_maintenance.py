from __future__ import annotations

import threading
import time

from core.beichen_hub.maintenance import (
    ModuleHealthMaintenance,
    ModuleHealthMaintenanceConfig,
    ModuleHealthTarget,
)


def test_stop_start_waits_for_blocked_health_before_restarting() -> None:
    entered = threading.Event()
    release = threading.Event()
    lock = threading.Lock()
    active = 0
    max_active = 0
    calls = 0

    def health() -> dict[str, str]:
        nonlocal active, max_active, calls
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

    maintenance = ModuleHealthMaintenance(
        lambda: (
            ModuleHealthTarget(
                module_id="test",
                display_name="Test",
                health=health,
            ),
        ),
        config=ModuleHealthMaintenanceConfig(
            heartbeat_interval_seconds=0.001,
        ),
    )
    callbacks = {
        "submit_event": lambda event: None,
        "get_run": lambda run_id: None,
    }
    try:
        maintenance.start(**callbacks)
        assert entered.wait(timeout=2)
        old_thread = maintenance._thread

        maintenance.stop()
        assert maintenance.health()["thread_alive"] is True
        assert maintenance._thread is old_thread

        maintenance.start(**callbacks)
        assert maintenance._thread is old_thread
        time.sleep(0.05)
        assert max_active == 1

        release.set()
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            with lock:
                restarted = calls >= 2
            if restarted and maintenance.health()["thread_alive"]:
                break
            time.sleep(0.005)
        assert calls >= 2
        assert maintenance.health()["thread_alive"] is True
        assert maintenance._thread is not old_thread
        assert max_active == 1
    finally:
        release.set()
        maintenance.stop()
