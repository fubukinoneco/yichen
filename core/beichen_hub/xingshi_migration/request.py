from __future__ import annotations

from datetime import UTC, datetime
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

from ..contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
)

MIGRATION_REQUEST_OPERATION = "beichen.xingshi.migration.request"
MIGRATION_REQUEST_SOURCE = "beichen.xingshi.migration.request"
HOST_SCOPE_METADATA = "beichen_trusted_host_scope"
ZIP32_STORED_MAX_BYTES = 2_147_483_647


class MigrationTaskBudget(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    archive_bytes: int = Field(ge=22, le=ZIP32_STORED_MAX_BYTES)
    material_bytes: int = Field(ge=0, le=ZIP32_STORED_MAX_BYTES)
    materials: int = Field(ge=1, le=4096)
    inventory_bytes: int = Field(ge=1, le=4_194_304)
    guide_bytes: int = Field(ge=1, le=4_194_304)

    @model_validator(mode="after")
    def within_archive(self) -> MigrationTaskBudget:
        if self.material_bytes > self.archive_bytes:
            raise ValueError("material budget exceeds archive budget")
        return self


class MigrationTaskRequest(BaseModel):
    """A registered native request, not an authorization or completion fact."""

    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    schema_version: Literal[1]
    operation_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    request_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    kind: Literal["export", "import"]
    actor_id: str = Field(min_length=1, max_length=160)
    workspace_id: str = Field(min_length=1, max_length=160)
    captured_scope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    created_at_unix_ms: int = Field(gt=0, le=253_402_300_799_000)
    expires_at_unix_ms: int = Field(gt=0, le=253_402_300_799_000)
    budget: MigrationTaskBudget

    @model_validator(mode="after")
    def valid_request(self) -> MigrationTaskRequest:
        if any(
            character.isspace() or ord(character) < 32
            for value in (self.actor_id, self.workspace_id)
            for character in value
        ):
            raise ValueError("invalid migration owner")
        if not 0 < self.expires_at_unix_ms - self.created_at_unix_ms <= 86_400_000:
            raise ValueError("migration request lifetime exceeds one day")
        return self


def build_migration_request_event(request: MigrationTaskRequest) -> InboundEvent:
    if request.kind != "export":
        raise ValueError("xingshi.migration.automatic_import_retired")
    identity = {"owner_id": request.actor_id, "workspace_id": request.workspace_id}
    return InboundEvent(
        event_id=f"evt_{request.request_id}",
        deduplication_key=f"xingshi-migration:{request.operation_id}",
        event_type=EventType.SYSTEM_EVENT,
        occurred_at=datetime.fromtimestamp(request.created_at_unix_ms / 1000, UTC),
        source=SourceContext(
            adapter="beichen_internal",
            instance_id=MIGRATION_REQUEST_SOURCE,
            module_id=MIGRATION_REQUEST_SOURCE,
            external_event_id=request.request_id,
            metadata=identity,
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id=MIGRATION_REQUEST_SOURCE,
            metadata=identity,
        ),
        session=SessionContext(
            session_id=f"xingshi-migration:{request.operation_id}",
            scope=SessionScope.INTERNAL,
            thread_id=request.operation_id,
            metadata=identity,
        ),
        direct_user_interaction=False,
        reply_target=None,
        execution=ExecutionContext(control_mode=ControlMode.WORKSPACE),
        payload=SystemEventPayload(
            event_name=MIGRATION_REQUEST_SOURCE,
            content=[
                TextContentPart(
                    text=(
                        "Prepare the requested Xingshi export using the task-scoped migration tools. "
                        "Inspect the actual owned data, cognitive chain, and configuration; capture "
                        "read-only materials and write a complete package-specific reconstruction guide. "
                        "Unknown custom fields and relationships must be preserved. Inventory every "
                        "captured material and explain capture points and cross-store consistency gaps. "
                        "Do not collect identity roots, device keys, OS credentials, sessions, leases, "
                        "or channel secrets. Target channel secrets require local reconfiguration. "
                        "Do not pause, freeze, revoke, move backup cursors, delete, or modify the source. "
                        "Ordinary source tasks and memory continue normally. This request does not "
                        "authorize target memory replacement or generic shell/DDL. Sealing freezes "
                        "the exact inventory and guide revision. Report success only from the native "
                        "completed package receipt; an accepted task or model message is not completion. "
                        "The v1 ZIP32 Stored profile is limited to less than 2 GiB. Exceeding the task "
                        "budget requires fewer materials, not truncation or partial success."
                    )
                )
            ],
            data={"migration_request": request.model_dump(mode="json")},
        ),
        metadata={"xingshi_migration_request": request.operation_id},
    )


def trusted_migration_request(event: object) -> MigrationTaskRequest | None:
    if not isinstance(event, InboundEvent) or not isinstance(event.payload, SystemEventPayload):
        return None
    try:
        request = MigrationTaskRequest.model_validate(event.payload.data.get("migration_request"))
        expected = build_migration_request_event(request)
    except (ValueError, TypeError, OverflowError, OSError):
        return None
    scope = event.source.metadata.get(HOST_SCOPE_METADATA)
    if (
        not isinstance(scope, dict)
        or set(scope) != {
            "owner_id", "principal_id", "workspace_id", "desktop_session_id", "desktop_worker_generation"
        }
        or scope["owner_id"] != request.actor_id
        or scope["workspace_id"] != request.workspace_id
        or any(
            not isinstance(scope[field], str) or not scope[field]
            for field in ("owner_id", "principal_id", "workspace_id", "desktop_session_id")
        )
        or type(scope["desktop_worker_generation"]) is not int
        or scope["desktop_worker_generation"] < 1
    ):
        return None
    expected = expected.model_copy(
        update={
            "source": expected.source.model_copy(
                update={"metadata": {**expected.source.metadata, HOST_SCOPE_METADATA: scope}}
            )
        }
    )
    if event.model_dump(exclude={"received_at"}) != expected.model_dump(exclude={"received_at"}):
        return None
    return request
