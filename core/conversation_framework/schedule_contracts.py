"""Pure durable schedule metadata; no grants or proof of dispatch."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import (
    AfterValidator, Field, JsonValue, TypeAdapter, field_validator, model_validator,
)

from .schedule_models import (
    ExistingConversationTarget, MutationResult, NewConversationTarget, ObjectId,
    OwnerKey, Revision, ScheduleDefinition, ScheduleRecord, ScheduleTarget, UnixMs,
)
from .schedule_timing import previous_due
from .storage import canonical as _canonical, digest as _digest
from .wire import StrictModel

__all__ = [
    "ObjectId", "UnixMs", "Revision", "OwnerKey",
    "ExistingConversationTarget", "NewConversationTarget", "ScheduleTarget",
    "ScheduleDefinition", "ScheduleRecord", "MutationResult",
    "OccurrenceRecord", "ControlReceipt", "ScheduleState",
    "UNRESOLVED_OUTCOMES", "occurrence_id_for", "operation_key",
]


class _StateModel(StrictModel, revalidate_instances="always"):
    """Recheck instances, including unchecked model_copy updates."""


def _valid_operation_id(value: str) -> str:
    if not value.strip() or "\0" in value:
        raise ValueError("operation_id must be nonblank and contain no NUL")
    return value


_OperationId = Annotated[
    str, Field(strict=True, min_length=1, max_length=256),
    AfterValidator(_valid_operation_id),
]
_Hash = Annotated[
    str, Field(strict=True, min_length=64, max_length=64, pattern=r"^[0-9a-f]{64}$"),
]
_UNIX_MS = TypeAdapter(UnixMs)
_OPERATION_ID = TypeAdapter(_OperationId)
UNRESOLVED_OUTCOMES = frozenset({"claimed", "accepted", "unknown"})


def occurrence_id_for(schedule: ScheduleRecord, due: int) -> str:
    schedule = ScheduleRecord.model_validate(schedule)
    due = _UNIX_MS.validate_python(due)
    return _digest([schedule.schedule_id, schedule.revision, due])[:32]


def operation_key(owner: OwnerKey, operation_id: str) -> str:
    owner = OwnerKey.model_validate(owner)
    operation_id = _OPERATION_ID.validate_python(operation_id)
    return _digest([owner.subject_id, owner.workspace_id, operation_id])


class OccurrenceRecord(_StateModel):
    occurrence_id: ObjectId
    # A detached, validated snapshot; the frozen reference is shallow, not authority.
    schedule: ScheduleRecord = Field(frozen=True)
    due_unix_ms: UnixMs
    claimed_at_unix_ms: UnixMs
    updated_at_unix_ms: UnixMs
    outcome: Literal[
        "claimed", "accepted", "unknown", "rejected", "completed", "failed",
        "cancelled", "missed",
    ]
    receipt: dict[str, JsonValue] = Field(default_factory=dict)

    @field_validator("receipt")
    @classmethod
    def bounded_receipt(cls, value: dict[str, JsonValue]) -> dict[str, JsonValue]:
        try:
            size = len(_canonical(value))
        except (TypeError, ValueError, RecursionError) as exc:
            raise ValueError("receipt must be finite, acyclic UTF-8 JSON") from exc
        if size > 8192:
            raise ValueError("receipt exceeds 8192 canonical JSON UTF-8 bytes")
        return value

    @model_validator(mode="after")
    def valid_occurrence(self) -> OccurrenceRecord:
        if self.updated_at_unix_ms < self.claimed_at_unix_ms:
            raise ValueError("updated_at_unix_ms must be >= claimed_at_unix_ms")
        if previous_due(self.schedule.definition.timing, self.due_unix_ms) != self.due_unix_ms:
            raise ValueError("due_unix_ms must be an actual scheduled occurrence")
        if self.occurrence_id != occurrence_id_for(self.schedule, self.due_unix_ms):
            raise ValueError("occurrence_id must match the snapshot and due_unix_ms")
        return self


class ControlReceipt(_StateModel):
    owner: OwnerKey
    operation_id: _OperationId
    fingerprint: _Hash
    result: MutationResult


class ScheduleState(_StateModel):
    version: Literal[1]
    generation: int = Field(strict=True, ge=0)
    schedules: dict[ObjectId, ScheduleRecord] = Field(max_length=128)
    operations: dict[_Hash, ControlReceipt] = Field(max_length=2048)
    occurrences: dict[ObjectId, OccurrenceRecord] = Field(max_length=1024)

    @field_validator("version", mode="before")
    @classmethod
    def exact_version(cls, value: object) -> object:
        if type(value) is not int:
            raise ValueError("version must be integer 1")
        return value

    @model_validator(mode="after")
    def consistent_metadata(self) -> ScheduleState:
        unresolved: set[str] = set()
        for key, schedule in self.schedules.items():
            if key != schedule.schedule_id:
                raise ValueError("schedule key must match schedule_id")
        for key, occurrence in self.occurrences.items():
            if key != occurrence.occurrence_id:
                raise ValueError("occurrence key must match occurrence_id")
            snapshot = occurrence.schedule
            current = self.schedules.get(snapshot.schedule_id)
            if current is not None and (
                snapshot.owner != current.owner or snapshot.revision > current.revision
            ):
                raise ValueError("occurrence snapshot owner/revision conflicts with current schedule")
            if occurrence.outcome in UNRESOLVED_OUTCOMES:
                if snapshot.schedule_id in unresolved:
                    raise ValueError("only one unresolved occurrence is allowed per schedule")
                unresolved.add(snapshot.schedule_id)
        for key, operation in self.operations.items():
            if key != operation_key(operation.owner, operation.operation_id):
                raise ValueError("operation key must match owner and operation_id")
            result = operation.result
            current = self.schedules.get(result.schedule_id)
            if current is not None and (
                operation.owner != current.owner or result.revision > current.revision
            ):
                raise ValueError("operation result owner/revision conflicts with current schedule")
        return self
