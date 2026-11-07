from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from ..errors import HUB_SCHEDULE_INVALID, HubRuntimeError


class SchedulerConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    poll_seconds: float = Field(default=0.2, gt=0)
    due_batch_size: int = Field(default=100, ge=1, le=1000)


class SchedulerConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> SchedulerConfig:
        try:
            with (self.config_dir / "scheduling.json").open(
                "r",
                encoding="utf-8",
            ) as handle:
                return SchedulerConfig.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_SCHEDULE_INVALID,
                f"invalid scheduler configuration: {exc}",
            ) from exc
