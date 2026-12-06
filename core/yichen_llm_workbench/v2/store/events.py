from __future__ import annotations

from dataclasses import dataclass
from typing import Any
from uuid import uuid4

from pydantic import Field, JsonValue, ValidationInfo, field_validator, model_validator

from ..contracts import (
    ArtifactRef,
    WorkbenchV2Contract,
    _ContractPayloadContext,
    _validate_owned_json_payload,
    canonical_sha256,
)
from ..identity_contracts import AgentIdentityRef, REFERENCE_PATTERN, SHA256_PATTERN


TASK_SNAPSHOT_EVENT = "task.snapshot"
MAIN_AGENT_SNAPSHOT_EVENT = "main_agent.snapshot"
LIFECYCLE_STATE_DELTA_EVENT = "lifecycle.state_delta"
LIFECYCLE_COMMAND_COMMITTED_EVENT = "lifecycle.command_committed"
STARTUP_NAME_OCCUPANCY_RETIRED_EVENT = "identity.startup_name_occupancy_retired"
AGENT_SESSION_SNAPSHOT_EVENT = "agent_session.snapshot"
CHILD_RESULT_SNAPSHOT_EVENT = "child_result.snapshot"
INBOX_UPSERT_EVENT = "inbox.upsert"
INBOX_CONSUMED_EVENT = "inbox.consumed"
CHECKPOINT_ANCHORED_EVENT = "checkpoint.anchored"
FINAL_LEDGER_COMMITTED_EVENT = "final_ledger.committed"

HLC_ADVANCED_EVENT = "identity.hlc_advanced"
IDENTITY_RESERVED_EVENT = "identity.reserved"
IDENTITY_PUBLISHED_EVENT = "identity.published"
NAME_LEASE_RELEASED_EVENT = "identity.name_released"
NAME_LEASE_RELEASE_FAILED_EVENT = "identity.name_release_failed"


@dataclass(frozen=True, slots=True)
class _EventCreationContext(_ContractPayloadContext):
    pass


class LedgerEvent(WorkbenchV2Contract):
    event_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    event_type: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    task_execution_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    agent_owner: AgentIdentityRef | None = None
    payload: dict[str, JsonValue]
    payload_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    occurred_at_unix_ms: int = Field(ge=0)

    @field_validator("payload", mode="wrap")
    @classmethod
    def copy_payload(cls, value: Any, handler: Any, info: ValidationInfo) -> Any:
        return _validate_owned_json_payload(value, handler, info)

    @model_validator(mode="after")
    def validate_event(self, info: ValidationInfo) -> "LedgerEvent":
        payload_sha256 = canonical_sha256(self.payload)
        if (
            isinstance(info.context, _EventCreationContext)
            and info.context.target is self
        ):
            object.__setattr__(self, "payload_sha256", payload_sha256)
        elif payload_sha256 != self.payload_sha256:
            raise ValueError("ledger event payload digest does not match")
        artifact_ids = [item.artifact_ref for item in self.artifact_refs]
        if len(set(artifact_ids)) != len(artifact_ids):
            raise ValueError("ledger event artifact references must be unique")
        return self

    @classmethod
    def create(
        cls,
        *,
        event_type: str,
        payload: dict[str, JsonValue],
        occurred_at_unix_ms: int,
        event_id: str | None = None,
        task_execution_id: str | None = None,
        agent_owner: AgentIdentityRef | None = None,
        artifact_refs: tuple[ArtifactRef, ...] = (),
        _payload_owner: WorkbenchV2Contract | None = None,
    ) -> "LedgerEvent":
        target = cls.__new__(cls)
        payload_fields = dict(
            event_id=event_id or f"event-{uuid4().hex}",
            event_type=event_type,
            task_execution_id=task_execution_id,
            agent_owner=agent_owner,
            payload=payload,
            payload_sha256="0" * 64,
            artifact_refs=artifact_refs,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        return cls.__pydantic_validator__.validate_python(
            payload_fields,
            self_instance=target,
            context=_EventCreationContext(target=target, payload_owner=_payload_owner),
        )


__all__ = [
    "AGENT_SESSION_SNAPSHOT_EVENT",
    "CHECKPOINT_ANCHORED_EVENT",
    "CHILD_RESULT_SNAPSHOT_EVENT",
    "FINAL_LEDGER_COMMITTED_EVENT",
    "HLC_ADVANCED_EVENT",
    "IDENTITY_PUBLISHED_EVENT",
    "IDENTITY_RESERVED_EVENT",
    "INBOX_CONSUMED_EVENT",
    "INBOX_UPSERT_EVENT",
    "LedgerEvent",
    "MAIN_AGENT_SNAPSHOT_EVENT",
    "LIFECYCLE_STATE_DELTA_EVENT",
    "LIFECYCLE_COMMAND_COMMITTED_EVENT",
    "STARTUP_NAME_OCCUPANCY_RETIRED_EVENT",
    "NAME_LEASE_RELEASED_EVENT",
    "NAME_LEASE_RELEASE_FAILED_EVENT",
    "TASK_SNAPSHOT_EVENT",
]
