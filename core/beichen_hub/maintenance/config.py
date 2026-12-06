from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError


class LLMCoreMaintenanceConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    enabled: bool = True
    heartbeat_interval_seconds: float = Field(default=1800.0, gt=0)
    repair_recheck_seconds: float = Field(default=60.0, gt=0)


class LLMCoreMaintenanceConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> LLMCoreMaintenanceConfig:
        try:
            with (self.config_dir / "llm_core.json").open(
                "r",
                encoding="utf-8",
            ) as handle:
                return LLMCoreMaintenanceConfig.model_validate(
                    json.load(handle)
                )
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise ValueError(
                f"invalid LLM Core maintenance configuration: {exc}"
            ) from exc
