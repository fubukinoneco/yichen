from __future__ import annotations

import pytest

from core.automation import (
    AutomationExecutionMode,
    AutomationRegistry,
    AutomationTaskRegistration,
)


def _task(*, make_up: bool = False) -> AutomationTaskRegistration:
    return AutomationTaskRegistration(
        task_id="lifecycle.example",
        name_zh="示例巡检",
        name_en="Example Health Check",
        module_id="lifecycle_maintenance",
        module_name="生命周期维护",
        trigger={"trigger_type": "interval", "interval_seconds": 60},
        execution_mode=AutomationExecutionMode.SCRIPT,
        make_up=make_up,
        planner="系统预置 / 生命周期维护",
        content="执行一次健康巡检。",
        goal="发现异常。",
        controls=("view", "run_once"),
        health_provider=lambda: {"status": "healthy"},
    )


def test_registry_projects_standard_fields_without_owning_execution() -> None:
    registry = AutomationRegistry()
    registry.register(_task())

    item = registry.snapshot()[0]

    assert item["display_name"] == "示例巡检"
    assert item["task_name"] == {"zh": "示例巡检", "en": "Example Health Check"}
    assert item["module"] == {
        "id": "lifecycle_maintenance",
        "name": "生命周期维护",
    }
    assert item["execution_mode_label"] == "自动化脚本"
    assert item["make_up_label"] == "否"
    assert item["manual_run_supported"] is True
    assert item["health"]["status"] == "healthy"


def test_registry_alerts_once_on_sixth_failure_and_resets_on_success() -> None:
    alerts: list[dict] = []
    registry = AutomationRegistry(alert_sink=alerts.append)
    registry.register(_task())

    for index in range(5):
        result = registry.observe_result(
            "lifecycle.example",
            success=False,
            summary=f"failure {index + 1}",
        )
        assert result["alert_sent"] is False
    result = registry.observe_result(
        "lifecycle.example",
        success=False,
        summary="failure 6",
    )
    assert result["alert_sent"] is True
    assert len(alerts) == 1
    assert alerts[0]["reason"] == "sixth_consecutive_failure"
    assert len(alerts[0]["recent_failures"]) == 6

    result = registry.observe_result(
        "lifecycle.example",
        success=False,
        summary="failure 7",
    )
    assert result["alert_sent"] is False
    assert len(alerts) == 1

    registry.observe_result("lifecycle.example", success=True)
    assert registry.snapshot()[0]["health"]["consecutive_failures"] == 0


def test_make_up_task_does_not_use_lifecycle_failure_alert() -> None:
    alerts: list[dict] = []
    registry = AutomationRegistry(alert_sink=alerts.append)
    registry.register(_task(make_up=True))

    for _ in range(6):
        registry.observe_result("lifecycle.example", success=False)

    assert alerts == []


def test_registry_rejects_duplicate_ids() -> None:
    registry = AutomationRegistry()
    registry.register(_task())
    with pytest.raises(ValueError, match="already registered"):
        registry.register(_task())

