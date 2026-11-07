from __future__ import annotations

import hashlib
import unicodedata
from datetime import datetime
from enum import StrEnum
from typing import Annotated
from uuid import uuid4

from pydantic import Field, StringConstraints, field_validator, model_validator

from ..contracts.common import (
    ContractModel,
    EventId,
    RunId,
    ensure_utc,
    utc_now,
)
from ..contracts.work_thread import LogicalWorkThreadRef


AgentTaskId = Annotated[
    str,
    StringConstraints(strip_whitespace=True, min_length=1, max_length=128),
]
AgentTaskCorrelation = Annotated[
    str,
    StringConstraints(strip_whitespace=True, min_length=1, max_length=256),
]

DEFAULT_AGENT_TASK_WAIT_SECONDS = 24 * 60 * 60


def new_agent_task_id() -> AgentTaskId:
    return f"batk_{uuid4().hex}"


def feedback_event_id_for_task(task_id: str) -> EventId:
    """Return the one stable event id reserved for a task's final feedback."""

    if not isinstance(task_id, str) or not task_id.strip():
        raise ValueError("task_id must be a non-empty string")
    digest = hashlib.sha256(
        f"beichen-agent-task-feedback:{task_id}".encode("utf-8")
    ).hexdigest()[:32]
    return f"evt_{digest}"


class AgentTaskStatus(StrEnum):
    WAITING = "waiting"
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    TIMED_OUT = "timed_out"
    CANCELLED = "cancelled"

    @property
    def terminal(self) -> bool:
        return self is not AgentTaskStatus.WAITING


class AgentTask(ContractModel):
    """The small, Beichen-owned record for one asynchronous feedback wait.

    This model deliberately has no Workbench agent, model, channel, or task
    tree fields.  ``feedback_correlation`` is only the ingress lookup key.
    """

    task_id: AgentTaskId = Field(default_factory=new_agent_task_id)
    task_name: str = Field(min_length=1, max_length=10)
    task_summary: str = Field(min_length=1, max_length=4_096)
    owner_run_id: RunId
    logical_work_thread_ref: LogicalWorkThreadRef | None = None
    business_target_ref: str | None = Field(default=None, max_length=512)
    related_to_hint: str = Field(default="", max_length=512)
    feedback_prompt: str = Field(default="", max_length=2048)
    feedback_correlation: AgentTaskCorrelation
    status: AgentTaskStatus = AgentTaskStatus.WAITING
    created_at: datetime = Field(default_factory=utc_now)
    deadline_at: datetime
    deadline_updated_at: datetime
    finished_at: datetime | None = None
    result_summary: str | None = Field(default=None, max_length=8_192)
    failure_summary: str | None = Field(default=None, max_length=8_192)
    feedback_event_id: EventId | None = None
    feedback_accepted_at: datetime | None = None
    terminal_disposition: str | None = Field(
        default=None,
        pattern=r"^(completed|failed|blocked|cancelled)$",
    )
    task_kind: str = Field(default="local_wait", pattern=r"^(local_wait|workbench_task)$")
    revision: int = Field(default=1, ge=1)

    @field_validator(
        "task_name",
        "task_summary",
        "result_summary",
        "failure_summary",
        "business_target_ref",
        "related_to_hint",
        "feedback_prompt",
    )
    @classmethod
    def validate_text(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if any(
            unicodedata.category(character) == "Cc"
            and character not in {"\r", "\n", "\t"}
            for character in value
        ):
            raise ValueError("agent task text contains a disallowed control character")
        return value

    @field_validator(
        "created_at",
        "deadline_at",
        "deadline_updated_at",
        "finished_at",
        "feedback_accepted_at",
    )
    @classmethod
    def validate_times(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_state(self) -> "AgentTask":
        if self.deadline_at <= self.created_at:
            raise ValueError("agent task deadline must be after creation")
        if self.deadline_updated_at < self.created_at:
            raise ValueError("agent task deadline update cannot precede creation")
        if self.feedback_accepted_at is not None and self.feedback_event_id is None:
            raise ValueError("accepted feedback requires a feedback event id")
        if not self.status.terminal:
            if any(
                value is not None
                for value in (
                    self.finished_at,
                    self.result_summary,
                    self.failure_summary,
                    self.feedback_event_id,
                    self.feedback_accepted_at,
                    self.terminal_disposition,
                )
            ):
                raise ValueError("waiting tasks cannot contain terminal data")
            return self
        if self.finished_at is None:
            raise ValueError("terminal agent tasks require finished_at")
        if self.status is AgentTaskStatus.SUCCEEDED:
            if self.result_summary is None or self.failure_summary is not None:
                raise ValueError("successful tasks require only a result summary")
        elif self.status in {
            AgentTaskStatus.FAILED,
            AgentTaskStatus.TIMED_OUT,
        }:
            if self.failure_summary is None or self.result_summary is not None:
                raise ValueError(
                    "failed or timed out tasks require only a failure summary"
                )
        elif self.result_summary is not None:
            raise ValueError("cancelled tasks cannot contain a result summary")
        allowed_dispositions = {
            AgentTaskStatus.SUCCEEDED: {"completed"},
            AgentTaskStatus.FAILED: {"failed", "blocked"},
            AgentTaskStatus.CANCELLED: {"cancelled"},
        }.get(self.status, set())
        if (
            self.terminal_disposition is not None
            and self.terminal_disposition not in allowed_dispositions
        ):
            raise ValueError("agent task terminal disposition does not match status")
        return self


class AgentTaskDeadlineChange(ContractModel):
    """The result of replacing or extending one waiting task's deadline."""

    task: AgentTask
    previous_deadline_at: datetime
    deadline_at: datetime

    @field_validator("previous_deadline_at", "deadline_at")
    @classmethod
    def validate_deadline_times(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_deadline_change(self) -> "AgentTaskDeadlineChange":
        if self.task.deadline_at != self.deadline_at:
            raise ValueError("deadline change does not match the task")
        return self
