"""Strict schedule field models; no authorization or lifecycle decisions."""

from __future__ import annotations

from typing import Annotated, Any, Literal
from unicodedata import category

from pydantic import Field, ValidationInfo, field_validator, model_validator

from .schedule_timing import TimingRule, validate_timing
from .wire import Digest, StrictModel

__all__ = [
    "ObjectId", "UnixMs", "Revision", "OwnerKey",
    "ExistingConversationTarget", "NewConversationTarget", "ScheduleTarget",
    "ScheduleDefinition", "ScheduleRecord", "MutationResult",
]

ObjectId = Annotated[str, Field(
    strict=True, min_length=32, max_length=32, pattern=r"^[0-9a-f]{32}$"
)]
UnixMs = Annotated[int, Field(strict=True, ge=0, le=253402300799999)]
Revision = Annotated[int, Field(strict=True, ge=1)]


class _ScheduleModel(StrictModel, revalidate_instances="always"):
    """Recheck nested instances, including unchecked model_copy updates."""


class OwnerKey(_ScheduleModel):
    """Owner metadata, not a permission grant."""

    subject_id: str = Field(min_length=1, max_length=128)
    workspace_id: str = Field(min_length=1, max_length=128)

    @field_validator("subject_id", "workspace_id", mode="before")
    @classmethod
    def valid_identity(cls, value: Any) -> str:
        if type(value) is not str:
            raise ValueError("owner identifiers must be exact strings")
        if any(char.isspace() or category(char) == "Cc" for char in value):
            raise ValueError("owner identifiers cannot contain whitespace or controls")
        return value


class ExistingConversationTarget(_ScheduleModel):
    kind: Literal["existing_conversation"]
    project_id: ObjectId
    conversation_id: ObjectId


class NewConversationTarget(_ScheduleModel):
    kind: Literal["new_conversation"]
    project_id: ObjectId | None = None


ScheduleTarget = Annotated[
    ExistingConversationTarget | NewConversationTarget, Field(discriminator="kind")
]


class _ScheduleDefinitionFields(_ScheduleModel):
    title: str = Field(min_length=1, max_length=128)
    prompt: str = Field(min_length=1)
    target: ScheduleTarget
    model_option_ref: str | None = Field(default=None, min_length=1, max_length=256)
    missed_policy: Literal["skip", "latest"] = "skip"
    enabled: bool = Field(default=True, strict=True)

    @field_validator("title", "prompt", "model_option_ref")
    @classmethod
    def valid_text(cls, value: str | None, info: ValidationInfo) -> str | None:
        if value is None:
            return value
        if not value.strip() or "\0" in value:
            raise ValueError("text must be nonblank and contain no NUL")
        try:
            encoded = value.encode("utf-8")
        except UnicodeError as exc:
            raise ValueError("text must be valid UTF-8") from exc
        if info.field_name == "prompt" and len(encoded) > 24576:
            raise ValueError("prompt must be at most 24576 UTF-8 bytes")
        return value


class ScheduleDefinition(_ScheduleDefinitionFields):
    timing: TimingRule

    @field_validator("timing", mode="before")
    @classmethod
    def valid_timing(cls, value: Any) -> TimingRule:
        return validate_timing(value)


class _AfterRule(_ScheduleModel):
    kind: Literal["after"]
    delay_seconds: int = Field(strict=True, ge=1, le=253402300799)


class ModelScheduleDefinition(_ScheduleDefinitionFields):
    """Model-facing input; only an absolute ScheduleDefinition is persisted."""

    timing: TimingRule | _AfterRule

    @field_validator("timing", mode="before")
    @classmethod
    def valid_timing(cls, value: Any) -> TimingRule | _AfterRule:
        if isinstance(value, _AfterRule) or (type(value) is dict and value.get("kind") == "after"):
            return _AfterRule.model_validate(value)
        return validate_timing(value)

    def resolve(self, now_ms: int) -> ScheduleDefinition:
        fields = self.model_dump(mode="python")
        if isinstance(self.timing, _AfterRule):
            fields["timing"] = {"kind": "once", "at_unix_ms": now_ms + self.timing.delay_seconds * 1000}
        return ScheduleDefinition.model_validate(fields)


class WorkbenchScheduleSource(_ScheduleModel):
    kind: Literal["workbench"] = "workbench"
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0)


class BeichenScheduleSource(_ScheduleModel):
    kind: Literal["beichen"] = "beichen"
    delegation: Digest


ScheduleSource = Annotated[WorkbenchScheduleSource | BeichenScheduleSource, Field(discriminator="kind")]


class ScheduleRecord(_ScheduleModel):
    schedule_id: ObjectId
    owner: OwnerKey
    revision: Revision
    definition: ScheduleDefinition
    next_due_unix_ms: UnixMs | None
    created_at_unix_ms: UnixMs
    updated_at_unix_ms: UnixMs
    # None is the original direct native-user path, including its old records.
    source: ScheduleSource | None = Field(default=None, exclude_if=lambda value: value is None)

    @model_validator(mode="after")
    def ordered_timestamps(self) -> ScheduleRecord:
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("updated_at_unix_ms must be >= created_at_unix_ms")
        return self


class MutationResult(_ScheduleModel):
    schedule_id: ObjectId
    revision: Revision
    changed: bool = Field(strict=True)
    removed: bool = Field(strict=True)
    next_due_unix_ms: UnixMs | None
