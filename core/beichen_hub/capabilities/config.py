from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from ..errors import HUB_CAPABILITY_CONFIG_INVALID, HubRuntimeError


class CapabilityOverride(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    enabled: bool | None = None
    description: str | None = Field(
        default=None,
        min_length=1,
        max_length=4096,
    )
    timeout_seconds: float | None = Field(default=None, gt=0)


class CapabilitiesConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    worker_threads: int = Field(default=4, ge=1, le=64)
    default_timeout_seconds: float = Field(default=30.0, gt=0)
    cancellation_poll_seconds: float = Field(default=0.05, gt=0)
    shutdown_wait_seconds: float = Field(default=2.0, ge=0)
    max_result_bytes: int = Field(
        default=1024 * 1024,
        ge=1024,
        le=1024 * 1024,
    )
    generation_history_limit: int = Field(default=8, ge=2, le=128)
    overrides: dict[str, CapabilityOverride] = Field(default_factory=dict)


class CapabilityConfigError(HubRuntimeError):
    def __init__(self, message: str) -> None:
        super().__init__(HUB_CAPABILITY_CONFIG_INVALID, message)


class CapabilityConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> CapabilitiesConfig:
        path = self.config_dir / "capabilities.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            return CapabilitiesConfig.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise CapabilityConfigError(
                "The Beichen capability configuration is invalid."
            ) from exc
