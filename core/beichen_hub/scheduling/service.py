from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Callable, Mapping
from datetime import datetime, timedelta
from typing import Any

from ..capabilities.provider import ToolExecutionContext
from ..contracts import (
    ExecutionContext,
    ScheduleExecutionMode,
    ScheduleId,
    ScheduleKind,
    ScheduleOwnership,
    ScheduledTask,
    TextContentPart,
    new_schedule_id,
    utc_now,
)
from ..errors import HUB_SCHEDULE_INVALID, HubRuntimeError
from .recurrence import CalendarRule, next_calendar_occurrence
from .repository import SQLiteScheduleRepository


FREE_PLAN_REQUEST_AUTHORITY_PROMPT = (
    "北辰真实自发的计划可自行设置，无需额外批准。用户发起的请求必须依据已认证的"
    "社会关系身份：核心管理员可申请；非核心用户仅在北辰社会关系核心执行开关开启时"
    "由北辰代为设置，该开关默认关闭。不得把用户请求改称北辰自发以绕过限制，"
    "planner 仅为审计说明。日常等是工作状态，不是身份，切换工作状态不改变权限。"
    "治理拒绝时报告实际工具回执，不要通过身份切换、另找工具或治理提案绕过。"
    "计划创建权限不替代到期执行时具体工具的现行权限。"
)


class ScheduleService:
    """Creates and edits durable free-plan schedule records."""

    def __init__(
        self,
        repository: SQLiteScheduleRepository,
        *,
        request_policy_provider: Callable[[], Mapping[str, Any]] | None = None,
    ) -> None:
        self._repository = repository
        self._request_policy_provider = request_policy_provider

    def creation_policy_prompt(self) -> str:
        if self._request_policy_provider is not None:
            value = self._request_policy_provider().get("prompt")
            if isinstance(value, str) and value.strip() and value.strip() != FREE_PLAN_REQUEST_AUTHORITY_PROMPT:
                return f"{FREE_PLAN_REQUEST_AUTHORITY_PROMPT}\n{value.strip()}"
        return FREE_PLAN_REQUEST_AUTHORITY_PROMPT

    def create(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> ScheduledTask:
        if context.execution_context is None:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "The current run has no execution policy for a scheduled task.",
            )
        now = utc_now()
        kind = self._parse_kind(arguments.get("kind"))
        calendar_rule = self._calendar_rule(arguments)
        run_at, interval, anchor, next_fire = self._timing(
            arguments,
            kind=kind,
            calendar_rule=calendar_rule,
            now=now,
        )
        title = self._text(
            arguments.get("name_zh", arguments.get("title")),
            "name_zh",
        )
        name_en = self._english_name(arguments.get("name_en"), title)
        execution_mode = self._parse_execution_mode(
            arguments.get("execution_mode", arguments.get("mode"))
        )
        script = self._script_payload(
            arguments.get("script", arguments.get("script_payload"))
        )
        script_hash = self._script_hash(arguments.get("script_sha256"), script)
        make_up = self._bool_argument(arguments, "make_up", default=False)
        make_up_instructions = (
            self._text(
                arguments.get("make_up_instructions"),
                "make_up_instructions",
            )
            if make_up
            else None
        )
        notify = self._bool_argument(
            arguments,
            "notify_beichen",
            default=self._bool_argument(arguments, "notify", default=False),
        )
        notification_prompt = (
            self._text(
                arguments.get("notification_prompt"),
                "notification_prompt",
            )
            if notify
            else None
        )
        planner, planner_display_name = self._planner(arguments)
        content = self._content(arguments.get("content"))
        goal = self._optional_text(arguments.get("goal"), "goal") or ""
        try:
            task = ScheduledTask(
                schedule_id=new_schedule_id(),
                title=title,
                name_zh=title,
                name_en=name_en,
                content=content,
                kind=kind,
                run_at=run_at,
                interval_seconds=interval,
                calendar_rule=calendar_rule,
                anchor_at=anchor,
                next_fire_at=next_fire,
                source=context.source,
                actor=context.actor,
                session=context.session,
                reply_target=context.reply_target,
                execution=ExecutionContext(
                    control_mode=context.control_mode,
                    work_mode_id=(
                        context.work_mode.definition.mode_id
                        if context.work_mode is not None
                        else None
                    ),
                ),
                created_by_run_id=context.run_id,
                ownership=ScheduleOwnership.FREE_PLAN,
                execution_mode=execution_mode,
                planner=planner,
                planner_display_name=planner_display_name,
                goal=goal,
                make_up=make_up,
                make_up_instructions=make_up_instructions,
                notify_beichen=notify,
                notification_prompt=notification_prompt,
                script=script,
                script_sha256=script_hash,
            )
        except ValueError as exc:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc
        return self._repository.create(task)

    def list(self, *, limit: int = 100, offset: int = 0) -> list[ScheduledTask]:
        return self._repository.list_tasks(limit=limit, offset=offset)

    def count(self) -> int:
        return self._repository.count_tasks()

    def latest_occurrences(self, schedule_ids: list[ScheduleId] | None = None) -> dict[ScheduleId, Any]:
        return self._repository.latest_occurrences(schedule_ids)

    def cancel(self, schedule_id: ScheduleId) -> ScheduledTask:
        return self._repository.cancel(schedule_id)

    def update(
        self,
        schedule_id: ScheduleId,
        arguments: dict[str, Any],
    ) -> ScheduledTask:
        current = self._repository.get(schedule_id)
        updates: dict[str, Any] = {
            "revision": current.revision + 1,
            "updated_at": utc_now(),
        }
        if "title" in arguments or "name_zh" in arguments:
            value = arguments.get("name_zh", arguments.get("title"))
            if value is not None:
                title = self._text(value, "name_zh")
                updates.update({"title": title, "name_zh": title})
        if "name_en" in arguments and arguments["name_en"] is not None:
            updates["name_en"] = self._english_name(arguments["name_en"], current.title)
        if "content" in arguments and arguments["content"] is not None:
            updates["content"] = self._content(arguments["content"])
        if "goal" in arguments and arguments["goal"] is not None:
            updates["goal"] = self._optional_text(arguments["goal"], "goal") or ""
        if "planner" in arguments and arguments["planner"] is not None:
            planner, display = self._planner_value(arguments["planner"])
            updates["planner"] = planner
            if "planner_display_name" not in arguments:
                updates["planner_display_name"] = display
        if "planner_display_name" in arguments and arguments["planner_display_name"] is not None:
            updates["planner_display_name"] = self._text(
                arguments["planner_display_name"], "planner_display_name"
            )
        if "make_up" in arguments:
            make_up = self._bool_argument(arguments, "make_up", default=current.make_up)
            updates["make_up"] = make_up
            updates["make_up_instructions"] = (
                self._text(arguments.get("make_up_instructions"), "make_up_instructions")
                if make_up and "make_up_instructions" in arguments
                else current.make_up_instructions
                if make_up
                else None
            )
        elif "make_up_instructions" in arguments and current.make_up:
            updates["make_up_instructions"] = self._text(
                arguments.get("make_up_instructions"), "make_up_instructions"
            )
        if "notify_beichen" in arguments or "notify" in arguments:
            notify = self._bool_argument(
                arguments,
                "notify_beichen",
                default=self._bool_argument(
                    arguments,
                    "notify",
                    default=current.notify_beichen,
                ),
            )
            updates["notify_beichen"] = notify
            updates["notification_prompt"] = (
                self._text(arguments.get("notification_prompt"), "notification_prompt")
                if notify and "notification_prompt" in arguments
                else current.notification_prompt
                if notify
                else None
            )
        elif "notification_prompt" in arguments and current.notify_beichen:
            updates["notification_prompt"] = self._text(
                arguments.get("notification_prompt"), "notification_prompt"
            )
        if "execution_mode" in arguments or "mode" in arguments:
            updates["execution_mode"] = self._parse_execution_mode(
                arguments.get("execution_mode", arguments.get("mode"))
            )
        if "script" in arguments or "script_payload" in arguments:
            script = self._script_payload(
                arguments.get("script", arguments.get("script_payload"))
            )
            updates["script"] = script
            updates["script_sha256"] = self._script_hash(
                arguments.get("script_sha256"), script
            )
        elif "script_sha256" in arguments:
            updates["script_sha256"] = self._script_hash(
                arguments["script_sha256"],
                current.script,
            )

        timing_fields = {
            "kind",
            "run_at",
            "first_run_at",
            "interval_seconds",
            "calendar_rule",
            "calendar",
        }
        if any(field in arguments for field in timing_fields):
            kind = self._parse_kind(arguments.get("kind", current.kind))
            merged = {
                "run_at": arguments.get(
                    "run_at",
                    current.run_at.isoformat() if current.run_at else None,
                ),
                "first_run_at": arguments.get("first_run_at"),
                "interval_seconds": arguments.get(
                    "interval_seconds",
                    current.interval_seconds,
                ),
                "calendar_rule": arguments.get(
                    "calendar_rule",
                    arguments.get("calendar", current.calendar_rule),
                ),
            }
            calendar_rule = self._calendar_rule(merged)
            run_at, interval, anchor, next_fire = self._timing(
                merged,
                kind=kind,
                calendar_rule=calendar_rule,
                now=utc_now(),
                current=current,
            )
            updates.update(
                {
                    "kind": kind,
                    "run_at": run_at,
                    "interval_seconds": interval,
                    "calendar_rule": calendar_rule,
                    "anchor_at": anchor,
                    "next_fire_at": next_fire,
                    "pending_make_up": [],
                    "pending_coalesced": False,
                }
            )
        try:
            updated = ScheduledTask.model_validate(current.model_copy(update=updates))
        except ValueError as exc:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc
        if updated.execution_mode == ScheduleExecutionMode.AUTOMATION_SCRIPT and updated.script is None:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, "automation_script schedules require script.")
        return self._repository.update(updated)

    def delete(self, schedule_id: ScheduleId) -> ScheduledTask:
        return self._repository.delete(schedule_id)

    @staticmethod
    def _parse_kind(value: Any) -> ScheduleKind:
        try:
            return ScheduleKind(str(value))
        except (TypeError, ValueError) as exc:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "kind must be once, interval, or calendar.",
            ) from exc

    @staticmethod
    def _parse_execution_mode(value: Any) -> ScheduleExecutionMode:
        if value is None:
            return ScheduleExecutionMode.NON_AUTOMATION_SCRIPT
        aliases = {
            "automation_script": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "automated_script": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "script": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "自动化脚本": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "non_automation_script": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "non_automated_script": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "beichen": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "prompt": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "非自动化脚本": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
        }
        try:
            return aliases[str(value).strip().lower()]
        except KeyError as exc:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "execution_mode must be automation_script or non_automation_script.",
            ) from exc

    def _timing(
        self,
        arguments: dict[str, Any],
        *,
        kind: ScheduleKind,
        calendar_rule: CalendarRule | None,
        now: datetime,
        current: ScheduledTask | None = None,
    ) -> tuple[datetime | None, int | None, datetime, datetime]:
        if kind == ScheduleKind.ONCE:
            if arguments.get("interval_seconds") is not None or calendar_rule is not None:
                raise HubRuntimeError(
                    HUB_SCHEDULE_INVALID,
                    "A one-time task cannot include interval_seconds or calendar_rule.",
                )
            raw = arguments.get("run_at")
            if raw is None and current is not None:
                raw = current.run_at.isoformat() if current.run_at else None
            run_at = self._datetime(raw, "run_at")
            return run_at, None, run_at, run_at
        if kind == ScheduleKind.INTERVAL:
            if arguments.get("run_at") is not None or calendar_rule is not None:
                raise HubRuntimeError(
                    HUB_SCHEDULE_INVALID,
                    "An interval task cannot include run_at or calendar_rule.",
                )
            raw_interval = arguments.get("interval_seconds")
            if raw_interval is None and current is not None:
                raw_interval = current.interval_seconds
            try:
                interval = int(raw_interval)
            except (TypeError, ValueError) as exc:
                raise HubRuntimeError(
                    HUB_SCHEDULE_INVALID,
                    "interval_seconds is required for interval tasks.",
                ) from exc
            if interval < 1:
                raise HubRuntimeError(HUB_SCHEDULE_INVALID, "interval_seconds must be at least 1.")
            first = arguments.get("first_run_at")
            if first is None and current is not None and "first_run_at" not in arguments:
                first = current.anchor_at.isoformat()
            anchor = (
                self._datetime(first, "first_run_at")
                if first is not None
                else now + timedelta(seconds=interval)
            )
            return None, interval, anchor, anchor
        if arguments.get("run_at") is not None or arguments.get("interval_seconds") is not None:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "A calendar task cannot include run_at or interval_seconds.",
            )
        if calendar_rule is None:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, "calendar_rule is required for calendar tasks.")
        first = arguments.get("first_run_at")
        if first is not None:
            anchor = self._datetime(first, "first_run_at")
            try:
                exact = next_calendar_occurrence(
                    calendar_rule,
                    anchor - timedelta(microseconds=1),
                    inclusive=True,
                )
            except ValueError as exc:
                raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc
            if exact != anchor:
                raise HubRuntimeError(
                    HUB_SCHEDULE_INVALID,
                    "first_run_at is not a real occurrence of calendar_rule.",
                )
        else:
            try:
                anchor = next_calendar_occurrence(calendar_rule, now)
            except ValueError as exc:
                raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc
        return None, None, anchor, anchor

    @staticmethod
    def _calendar_rule(arguments: dict[str, Any]) -> CalendarRule | None:
        value = arguments.get("calendar_rule", arguments.get("calendar"))
        if value is None:
            return None
        try:
            return value if isinstance(value, CalendarRule) else CalendarRule.model_validate(value)
        except ValueError as exc:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc

    @staticmethod
    def _datetime(value: Any, field: str) -> datetime:
        if isinstance(value, datetime):
            parsed = value
        elif isinstance(value, str):
            try:
                parsed = datetime.fromisoformat(value)
            except ValueError as exc:
                raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be an ISO 8601 datetime.") from exc
        else:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be an ISO 8601 datetime.")
        if parsed.tzinfo is None or parsed.utcoffset() is None:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must include an ISO 8601 timezone.")
        return parsed

    @staticmethod
    def _text(value: Any, field: str) -> str:
        if not isinstance(value, str) or not value.strip():
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be a non-empty string.")
        return value.strip()

    @staticmethod
    def _optional_text(value: Any, field: str) -> str | None:
        if value is None:
            return None
        if not isinstance(value, str):
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be a string.")
        return value.strip()

    @classmethod
    def _content(cls, value: Any) -> list[Any]:
        if isinstance(value, str):
            return [TextContentPart(text=cls._text(value, "content"))]
        if isinstance(value, list) and value:
            try:
                return [
                    item
                    if hasattr(item, "model_dump")
                    else TextContentPart.model_validate(item)
                    for item in value
                ]
            except ValueError as exc:
                raise HubRuntimeError(HUB_SCHEDULE_INVALID, str(exc)) from exc
        raise HubRuntimeError(HUB_SCHEDULE_INVALID, "content must be non-empty.")

    @classmethod
    def _english_name(cls, value: Any, title: str) -> str:
        if value is not None:
            return cls._text(value, "name_en")
        normalized = re.sub(r"[^a-zA-Z0-9]+", "_", title).strip("_").lower()
        return normalized or "scheduled_task"

    @classmethod
    def _planner(cls, arguments: dict[str, Any]) -> tuple[str, str]:
        value = arguments.get("planner")
        return ("beichen", "北辰中枢") if value is None else cls._planner_value(value)

    @classmethod
    def _planner_value(cls, value: Any) -> tuple[str, str]:
        if isinstance(value, dict):
            identifier = value.get("id", value.get("planner_id"))
            display = value.get("name", value.get("display_name"))
            ident = cls._text(identifier, "planner")
            return ident, cls._text(display or ident, "planner_display_name")
        identifier = cls._text(value, "planner")
        return identifier, identifier

    @staticmethod
    def _bool_argument(arguments: dict[str, Any], field: str, *, default: bool) -> bool:
        if field not in arguments or arguments[field] is None:
            return default
        value = arguments[field]
        if not isinstance(value, bool):
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be boolean.")
        return value

    @classmethod
    def _script_hash(cls, provided: Any, script: Any) -> str | None:
        if script is None:
            return None if provided is None else cls._hash_text(provided, "script_sha256")
        try:
            payload = json.dumps(
                script,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        except (TypeError, ValueError) as exc:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, "script must be JSON serializable.") from exc
        computed = hashlib.sha256(payload).hexdigest()
        if provided is None:
            return computed
        supplied = cls._hash_text(provided, "script_sha256")
        if supplied != computed:
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, "script_sha256 does not match script content.")
        return supplied

    @staticmethod
    def _script_payload(value: Any) -> dict[str, Any] | None:
        if value is None:
            return None
        if not isinstance(value, dict) or set(value) != {
            "capability_id",
            "arguments",
        }:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "script must contain only capability_id and arguments.",
            )
        capability_id = value.get("capability_id")
        arguments = value.get("arguments")
        if not isinstance(capability_id, str) or not capability_id.strip():
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "script capability_id must be a non-empty string.",
            )
        if not isinstance(arguments, dict):
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                "script arguments must be an object.",
            )
        return {
            "capability_id": capability_id.strip(),
            "arguments": arguments,
        }

    @staticmethod
    def _hash_text(value: Any, field: str) -> str:
        if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", value):
            raise HubRuntimeError(HUB_SCHEDULE_INVALID, f"{field} must be a SHA-256 hex digest.")
        return value.lower()
