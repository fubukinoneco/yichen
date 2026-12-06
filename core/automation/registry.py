"""Explicit registry for the system automation tasks.

The registry is deliberately a catalogue, not another scheduler.  A module
registers the task's display contract and the small set of callbacks that it
already owns.  The registry reads those callbacks for the automation page and
for health inspection; it never starts, stops, or discovers executors.
"""

from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any


class AutomationExecutionMode(StrEnum):
    """The two user-facing ways a task can do its work."""

    SCRIPT = "automation_script"
    BEICHEN = "non_automation_script"

    @property
    def display_name(self) -> str:
        return {
            AutomationExecutionMode.SCRIPT: "自动化脚本",
            AutomationExecutionMode.BEICHEN: "非自动化脚本",
        }[self]


HealthProvider = Callable[[], Mapping[str, Any]]
SettingsProvider = Callable[[], Mapping[str, Any]]
AlertSink = Callable[[Mapping[str, Any]], Any]


@dataclass(slots=True)
class _FailureState:
    count: int = 0
    alerted: bool = False
    recent: list[dict[str, Any]] = field(default_factory=list)


class AutomationFailureTracker:
    """Small, owner-driven failure streak tracker.

    It deliberately has no clock and no worker.  An owning executor calls
    :meth:`observe_result` after a real attempt; the sixth failure in one
    streak invokes the injected alert sink once.  A success or a settings
    change starts a fresh streak.
    """

    def __init__(self, alert_sink: AlertSink | None = None) -> None:
        self._lock = threading.RLock()
        self._states: dict[str, _FailureState] = {}
        self._alert_sink = alert_sink

    def set_alert_sink(self, alert_sink: AlertSink | None) -> None:
        with self._lock:
            self._alert_sink = alert_sink

    def observe_result(
        self,
        task_id: str,
        *,
        success: bool,
        summary: Mapping[str, Any] | str | None = None,
    ) -> dict[str, Any]:
        with self._lock:
            state = self._states.setdefault(task_id, _FailureState())
            if success:
                state.count = 0
                state.alerted = False
                state.recent.clear()
                return self._projection(task_id, state, alert_sent=False)
            state.count += 1
            if isinstance(summary, Mapping):
                detail = dict(summary)
            elif summary is None:
                detail = {}
            else:
                detail = {"summary": str(summary)}
            detail["failure_number"] = state.count
            state.recent.append(detail)
            del state.recent[:-6]
            should_alert = state.count >= 6 and not state.alerted
            alert_sent = False
            if should_alert:
                sink = self._alert_sink
                if sink is not None:
                    state.alerted = True
                    payload = {
                        "task_id": task_id,
                        "consecutive_failures": state.count,
                        "recent_failures": [dict(item) for item in state.recent],
                        "reason": "sixth_consecutive_failure",
                    }
                    try:
                        sink(payload)
                    except Exception:
                        # A local submission failure is not an alert receipt.
                        # Leave the streak eligible for a later retry.
                        state.alerted = False
                    else:
                        alert_sent = True
            return self._projection(task_id, state, alert_sent=alert_sent)

    def reset(self, task_id: str) -> dict[str, Any]:
        with self._lock:
            state = self._states.setdefault(task_id, _FailureState())
            state.count = 0
            state.alerted = False
            state.recent.clear()
            return self._projection(task_id, state, alert_sent=False)

    def snapshot(self, task_id: str) -> dict[str, Any]:
        with self._lock:
            return self._projection(
                task_id,
                self._states.setdefault(task_id, _FailureState()),
                alert_sent=False,
            )

    @staticmethod
    def _projection(
        task_id: str,
        state: _FailureState,
        *,
        alert_sent: bool,
    ) -> dict[str, Any]:
        return {
            "task_id": task_id,
            "consecutive_failures": state.count,
            "recent_failures": [dict(item) for item in state.recent],
            "failure_alert_sent": state.alerted,
            "alert_sent": alert_sent,
        }


@dataclass(frozen=True, slots=True)
class AutomationTaskRegistration:
    """A module-owned system task as seen by the unified catalogue.

    ``health_provider`` and ``settings_provider`` are intentionally read-only
    callbacks.  Any setting or manual-run mutation remains an application
    adapter to the owning module, which prevents this registry from becoming a
    second execution framework.
    """

    task_id: str
    name_zh: str
    name_en: str
    module_id: str
    module_name: str
    trigger: Mapping[str, Any]
    execution_mode: AutomationExecutionMode
    make_up: bool
    planner: str = "系统预置"
    content: str = ""
    goal: str = ""
    task_type: str = "system_script"
    code_ref: str = ""
    controls: tuple[str, ...] = ("view",)
    health_provider: HealthProvider | None = None
    settings_provider: SettingsProvider | None = None
    order: int = 0
    extra: Mapping[str, Any] = field(default_factory=dict)

    def __post_init__(self) -> None:
        for field_name in (
            "task_id",
            "name_zh",
            "name_en",
            "module_id",
            "module_name",
        ):
            value = getattr(self, field_name)
            if not isinstance(value, str) or not value.strip():
                raise ValueError(f"{field_name} must be a non-empty string")
        if not isinstance(self.make_up, bool):
            raise ValueError("make_up must be boolean")
        if len(set(self.controls)) != len(self.controls):
            raise ValueError("automation controls must be unique")

    @classmethod
    def from_mapping(
        cls,
        task: Mapping[str, Any],
        *,
        health_provider: HealthProvider | None = None,
        settings_provider: SettingsProvider | None = None,
    ) -> "AutomationTaskRegistration":
        """Adapt the legacy application projection without losing its fields."""

        raw_mode = task.get("execution_mode", AutomationExecutionMode.SCRIPT)
        try:
            mode = AutomationExecutionMode(str(raw_mode))
        except ValueError:
            mode = AutomationExecutionMode.SCRIPT
        controls = task.get("controls")
        if not isinstance(controls, (list, tuple)):
            controls = ("view",)
        planner = task.get("planner", "系统预置")
        if isinstance(planner, Mapping):
            planner = str(planner.get("display_name") or planner.get("name") or "系统预置")
        return cls(
            task_id=str(task["task_id"]),
            name_zh=str(task.get("name_zh") or task.get("display_name") or task["task_id"]),
            name_en=str(task.get("name_en") or task["task_id"]),
            module_id=str(task.get("module_id") or "unknown"),
            module_name=str(task.get("module_name") or task.get("module_id") or "未知模块"),
            trigger=dict(task.get("trigger") or {}),
            execution_mode=mode,
            make_up=bool(task.get("make_up", task.get("catch_up", False))),
            planner=str(planner),
            content=str(task.get("content") or task.get("description") or ""),
            goal=str(task.get("goal") or ""),
            task_type=str(task.get("task_type") or "system_script"),
            code_ref=str(task.get("code_ref") or ""),
            controls=tuple(str(item) for item in controls),
            health_provider=health_provider,
            settings_provider=settings_provider,
            order=int(task.get("order", 0)),
            extra={
                key: value
                for key, value in task.items()
                if key
                not in {
                    "task_id",
                    "name_zh",
                    "name_en",
                    "display_name",
                    "module_id",
                    "module_name",
                    "trigger",
                    "execution_mode",
                    "make_up",
                    "catch_up",
                    "planner",
                    "content",
                    "description",
                    "goal",
                    "task_type",
                    "code_ref",
                    "controls",
                    "order",
                }
            },
        )

    def snapshot(self) -> dict[str, Any]:
        """Return a stable, JSON-ready page/API projection."""

        if self.health_provider is None:
            health: dict[str, Any] = {}
        else:
            try:
                health = dict(self.health_provider())
            except Exception as exc:  # health inspection must not break the page
                health = {
                    "status": "unavailable",
                    "last_error_code": type(exc).__name__,
                }
        settings: dict[str, Any] = {}
        if self.settings_provider is not None:
            try:
                settings = dict(self.settings_provider())
            except Exception as exc:
                health.setdefault("settings_error", type(exc).__name__)

        trigger = dict(self.trigger)
        for key, value in settings.items():
            if key in trigger:
                trigger[key] = value
        planner = {
            "kind": "system",
            "display_name": self.planner,
        }
        content = self.content
        goal = self.goal
        result: dict[str, Any] = {
            "task_id": self.task_id,
            # Legacy field retained for existing clients.
            "display_name": self.name_zh,
            "name_zh": self.name_zh,
            "name_en": self.name_en,
            "task_name": {"zh": self.name_zh, "en": self.name_en},
            "module_id": self.module_id,
            "module_name": self.module_name,
            "owner_module_id": self.module_id,
            "owner_module_name": self.module_name,
            "module": {"id": self.module_id, "name": self.module_name},
            "trigger": trigger,
            "execution_time": trigger,
            "execution_mode": self.execution_mode.value,
            "execution_mode_label": self.execution_mode.display_name,
            "make_up": self.make_up,
            "make_up_label": "是" if self.make_up else "否",
            "catch_up": self.make_up,
            "planner": planner,
            "planner_display": self.planner,
            "content": content,
            "goal": goal,
            "content_and_goal": {"content": content, "goal": goal},
            "task_type": self.task_type,
            "code_ref": self.code_ref,
            "controls": list(self.controls),
            "manual_run_supported": "run_once" in self.controls,
            "editable_settings": settings,
            "health": health,
        }
        result.update(dict(self.extra))
        # Canonical fields must win over arbitrary legacy extras.
        result.update(
            {
                "task_id": self.task_id,
                "name_zh": self.name_zh,
                "name_en": self.name_en,
                "module_id": self.module_id,
                "module_name": self.module_name,
                "trigger": trigger,
                "execution_mode": self.execution_mode.value,
                "make_up": self.make_up,
                "controls": list(self.controls),
                "editable_settings": settings,
                "health": health,
            }
        )
        return result


class AutomationRegistry:
    """Thread-safe explicit catalogue; no scheduling or discovery behaviour."""

    component_name = "automation_registry"

    def __init__(self, *, alert_sink: AlertSink | None = None) -> None:
        self._lock = threading.RLock()
        self._registrations: dict[str, AutomationTaskRegistration] = {}
        self.failures = AutomationFailureTracker(alert_sink)

    def register(self, task: AutomationTaskRegistration) -> None:
        with self._lock:
            if task.task_id in self._registrations:
                raise ValueError(f"automation task already registered: {task.task_id}")
            self._registrations[task.task_id] = task

    def register_mapping(self, task: Mapping[str, Any]) -> None:
        self.register(AutomationTaskRegistration.from_mapping(task))

    def get(self, task_id: str) -> AutomationTaskRegistration:
        with self._lock:
            try:
                return self._registrations[task_id]
            except KeyError as exc:
                raise KeyError(f"unknown automation task: {task_id}") from exc

    def list(self) -> tuple[AutomationTaskRegistration, ...]:
        with self._lock:
            return tuple(
                sorted(
                    self._registrations.values(),
                    key=lambda item: (item.order, item.task_id),
                )
            )

    def snapshot(self) -> list[dict[str, Any]]:
        projections = []
        for task in self.list():
            projection = task.snapshot()
            projection["health"].update(self.failures.snapshot(task.task_id))
            projections.append(projection)
        return projections

    def observe_result(
        self,
        task_id: str,
        *,
        success: bool,
        summary: Mapping[str, Any] | str | None = None,
    ) -> dict[str, Any]:
        """Record one real owner result and return the current streak."""

        task = self.get(task_id)
        if task.make_up:
            # Starred/make-up tasks have their own business recovery path; do
            # not apply the lifecycle sixth-failure alert to them.
            return self.failures.reset(task_id) if success else self.failures.snapshot(task_id)
        return self.failures.observe_result(
            task_id,
            success=success,
            summary=summary,
        )

    def reset_failures(self, task_id: str) -> dict[str, Any]:
        self.get(task_id)
        return self.failures.reset(task_id)

    def health(self) -> dict[str, Any]:
        with self._lock:
            return {
                "status": "healthy",
                "registered_tasks": len(self._registrations),
                "task_ids": [task.task_id for task in self.list()],
            }
