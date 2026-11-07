from __future__ import annotations

from datetime import datetime, timezone
from enum import StrEnum
from typing import Any
from uuid import uuid4

from pydantic import BaseModel, Field


class MaintenanceAction(StrEnum):
    HEARTBEAT = "heartbeat"
    RELOAD_REPAIR = "reload_repair"
    FULL_RESTART = "full_restart"


class MaintenanceRequest(BaseModel):
    schema_version: str = "1.0"
    command_id: str = Field(default_factory=lambda: uuid4().hex)
    action: MaintenanceAction
    metadata: dict[str, Any] = Field(default_factory=dict)


class MaintenanceResult(BaseModel):
    schema_version: str = "1.0"
    command_id: str
    action: MaintenanceAction
    success: bool
    timestamp: datetime = Field(default_factory=lambda: datetime.now(timezone.utc))
    data: dict[str, Any] = Field(default_factory=dict)
    error: str | None = None

