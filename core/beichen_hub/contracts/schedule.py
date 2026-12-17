from __future__ import annotations

import hashlib
import json
from datetime import datetime
from enum import StrEnum
from typing import Any, Literal

from pydantic import Field, field_validator, model_validator

from .common import ContractModel, RunId, ScheduleId, ensure_utc, utc_now
from .content import ContentPart
from .event import (
    ActorReference,
    ExecutionContext,
    ReplyTarget,
    SessionContext,
    SourceContext,
)
from .run import HubRunStatus


class ScheduleKind(StrEnum):
    ONCE = "once"
    INTERVAL = "interval"
    CALENDAR = "calendar"


class ScheduleExecutionMode(StrEnum):
    """How a free plan is carried out when its occurrence is due."""

    AUTOMATION_SCRIPT = "automation_script"
    NON_AUTOMATION_SCRIPT = "non_automation_script"

    # Short aliases used by callers that treat the mode as an implementation
    # detail.  They keep one canonical serialized value.
    SCRIPT = "automation_script"
    BEICHEN = "non_automation_script"


class ScheduleOwnership(StrEnum):
    FREE_PLAN = "free_plan"
    SYSTEM = "system"


class ScheduleStatus(StrEnum):
    ACTIVE = "active"
    CANCELLED = "cancelled"
    COMPLETED = "completed"
    DELETED = "deleted"


class ScheduleOccurrenceStatus(StrEnum):
    CLAIMED = "claimed"
    SUBMITTED = "submitted"
    COALESCED = "coalesced"
    SKIPPED = "skipped"
    COMPLETED = "completed"
    FAILED = "failed"


class ScheduleRegisteredAuthority(ContractModel):
    """An explicitly approved local identity and a hard-permission ceiling."""

    owner_id: str = Field(min_length=1, max_length=256)
    native_principal_id: str = Field(min_length=1, max_length=256)
    workspace_id: str = Field(min_length=1, max_length=256)
    person_id: str = Field(min_length=5, max_length=256, pattern=r"^PID_")
    permission_group_id: str = Field(min_length=1, max_length=256)
    governance_revision: int = Field(strict=True, ge=1)
    permissions: tuple[Literal["workspace.write"], ...] = Field(min_length=1, max_length=1)


class ScheduledTask(ContractModel):
    schedule_id: ScheduleId
    # ``title`` is the old public field.  Keep it as the canonical Chinese
    # display name while accepting the new explicit name fields.
    title: str = Field(default="Scheduled task", min_length=1, max_length=256)
    name_zh: str | None = Field(default=None, min_length=1, max_length=256)
    name_en: str = Field(default="scheduled_task", min_length=1, max_length=256)
    content: list[ContentPart] = Field(min_length=1)
    kind: ScheduleKind
    run_at: datetime | None = None
    interval_seconds: int | None = Field(default=None, ge=1)
    # Kept as ``Any`` at class-definition time to avoid importing the
    # scheduling package while ``contracts`` itself is being initialized.
    # The validator below converts/validates it as a CalendarRule.
    calendar_rule: Any = None
    anchor_at: datetime
    next_fire_at: datetime
    status: ScheduleStatus = ScheduleStatus.ACTIVE
    source: SourceContext
    actor: ActorReference
    session: SessionContext
    reply_target: ReplyTarget | None = None
    execution: ExecutionContext
    created_by_run_id: RunId | None = None
    ownership: ScheduleOwnership = ScheduleOwnership.FREE_PLAN
    execution_mode: ScheduleExecutionMode = ScheduleExecutionMode.NON_AUTOMATION_SCRIPT
    planner: str = Field(default="beichen", min_length=1, max_length=256)
    planner_display_name: str = Field(
        default="北辰中枢",
        min_length=1,
        max_length=256,
    )
    goal: str = Field(default="", max_length=8192)
    make_up: bool = False
    make_up_instructions: str | None = Field(default=None, max_length=8192)
    notify_beichen: bool = False
    notification_prompt: str | None = Field(default=None, max_length=8192)
    # The script is intentionally opaque JSON.  Execution belongs to the
    # injected module-three owner port; this model never evaluates it.
    script: Any = None
    script_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    registered_authority: ScheduleRegisteredAuthority | None = None
    pending_make_up: list[datetime] = Field(default_factory=list)
    revision: int = Field(default=0, ge=0)
    last_run_id: RunId | None = None
    pending_coalesced: bool = False
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @model_validator(mode="before")
    @classmethod
    def populate_compatibility_names(cls, value: Any) -> Any:
        if not isinstance(value, dict):
            return value
        result = dict(value)
        title = result.get("title")
        name_zh = result.get("name_zh")
        if title is None and isinstance(name_zh, str) and name_zh.strip():
            result["title"] = name_zh
        elif "name_zh" not in result and isinstance(title, str) and title.strip():
            result["name_zh"] = title
        return result

    @field_validator(
        "run_at",
        "anchor_at",
        "next_fire_at",
        "pending_make_up",
        "created_at",
        "updated_at",
    )
    @classmethod
    def validate_time(cls, value: Any) -> Any:
        if isinstance(value, list):
            return [ensure_utc(item) for item in value]
        return ensure_utc(value) if value is not None else None

    @field_validator("script")
    @classmethod
    def validate_script(cls, value: Any) -> Any:
        if value is None:
            return None
        try:
            json.dumps(value, ensure_ascii=False)
        except (TypeError, ValueError) as exc:
            raise ValueError("schedule script must be JSON serializable") from exc
        return value

    @field_validator("calendar_rule", mode="before")
    @classmethod
    def validate_calendar_rule(cls, value: Any) -> Any:
        if value is None:
            return None
        # This import is intentionally deferred: scheduling.__init__ imports
        # the service, which in turn imports the contracts package.
        from ..scheduling.recurrence import CalendarRule

        try:
            return (
                value
                if isinstance(value, CalendarRule)
                else CalendarRule.model_validate(value)
            )
        except Exception as exc:
            raise ValueError(f"invalid calendar_rule: {exc}") from exc

    @field_validator("script_sha256")
    @classmethod
    def validate_script_hash(cls, value: str | None) -> str | None:
        return value.lower() if value is not None else None

    @field_validator("execution_mode", mode="before")
    @classmethod
    def normalize_execution_mode(cls, value: Any) -> Any:
        if value is None or isinstance(value, ScheduleExecutionMode):
            return value
        aliases = {
            "script": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "automated_script": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "自动化脚本": ScheduleExecutionMode.AUTOMATION_SCRIPT,
            "prompt": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "beichen": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "non_automated_script": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
            "非自动化脚本": ScheduleExecutionMode.NON_AUTOMATION_SCRIPT,
        }
        return aliases.get(str(value).strip().lower(), value)

    @property
    def english_name(self) -> str:
        return self.name_en

    @property
    def catch_up(self) -> bool:
        return self.make_up

    @property
    def free_plan(self) -> bool:
        return self.ownership == ScheduleOwnership.FREE_PLAN

    @model_validator(mode="after")
    def validate_schedule(self) -> "ScheduledTask":
        if self.kind == ScheduleKind.ONCE:
            if self.run_at is None or self.interval_seconds is not None:
                raise ValueError("once schedule requires only run_at")
            if self.anchor_at != self.run_at:
                raise ValueError("once schedule anchor must equal run_at")
            if self.calendar_rule is not None:
                raise ValueError("once schedule cannot include calendar_rule")
        elif self.kind == ScheduleKind.INTERVAL:
            if self.interval_seconds is None or self.run_at is not None:
                raise ValueError(
                    "interval schedule requires only interval_seconds"
                )
            if self.calendar_rule is not None:
                raise ValueError("interval schedule cannot include calendar_rule")
        else:
            if (
                self.calendar_rule is None
                or self.run_at is not None
                or self.interval_seconds is not None
            ):
                raise ValueError(
                    "calendar schedule requires only calendar_rule"
                )
        if self.make_up and not self.make_up_instructions:
            raise ValueError("make_up schedules require make_up_instructions")
        if self.notify_beichen and not self.notification_prompt:
            raise ValueError("notifying schedules require notification_prompt")
        if self.execution_mode == ScheduleExecutionMode.AUTOMATION_SCRIPT:
            if self.script is None or self.script_sha256 is None:
                raise ValueError(
                    "automation_script schedules require script and script_sha256"
                )
        if self.registered_authority is not None and (
            self.ownership != ScheduleOwnership.FREE_PLAN
            or self.execution_mode != ScheduleExecutionMode.NON_AUTOMATION_SCRIPT
            or self.script is not None
            or self.script_sha256 is not None
            or self.notify_beichen
        ):
            raise ValueError("registered authority belongs only to a free-plan wakeup, not a script or notification")
        if self.updated_at < self.created_at:
            raise ValueError("schedule update time cannot move backwards")
        return self


class ScheduleOccurrence(ContractModel):
    occurrence_key: str = Field(pattern=r"^occ_[0-9a-f]{64}$")
    schedule_id: ScheduleId
    scheduled_for: datetime
    deduplication_key: str = Field(min_length=1, max_length=512)
    status: ScheduleOccurrenceStatus
    trigger_event_id: str | None = None
    run_id: RunId | None = None
    run_status: HubRunStatus | None = None
    result_summary: str | None = Field(default=None, max_length=1024)
    plan_revision: int = Field(default=0, ge=0)
    script_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    receipt: dict[str, Any] | None = None
    missed_scheduled_for: list[datetime] = Field(default_factory=list)
    make_up_instructions: str | None = Field(default=None, max_length=8192)
    notification_prompt: str | None = Field(default=None, max_length=8192)
    notification_sent: bool = False
    notification_next_attempt_at: datetime | None = None
    notification_event_id: str | None = None
    notification_run_id: RunId | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator(
        "scheduled_for",
        "notification_next_attempt_at",
        "created_at",
        "updated_at",
    )
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @field_validator("missed_scheduled_for")
    @classmethod
    def validate_missed_times(cls, value: list[datetime]) -> list[datetime]:
        return [ensure_utc(item) for item in value]

    @field_validator("receipt")
    @classmethod
    def validate_receipt(cls, value: dict[str, Any] | None) -> dict[str, Any] | None:
        if value is None:
            return None
        try:
            json.dumps(value, ensure_ascii=False)
        except (TypeError, ValueError) as exc:
            raise ValueError("schedule receipt must be JSON serializable") from exc
        return value


def occurrence_key_for(
    schedule_id: ScheduleId,
    scheduled_for: datetime,
) -> str:
    canonical = f"{schedule_id}:{ensure_utc(scheduled_for).isoformat()}"
    return f"occ_{hashlib.sha256(canonical.encode('utf-8')).hexdigest()}"
