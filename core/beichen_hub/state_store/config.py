from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from ..errors import HUB_STATE_CONFIG_INVALID, HubRuntimeError


class RuntimeStateConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    data_directory: str = "./runtime_state/beichen_hub"
    database: str = "runtime_state.sqlite3"
    compression_threshold_bytes: int = Field(default=4096, ge=0)
    busy_timeout_ms: int = Field(default=5000, ge=1)


class RuntimeStateConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> RuntimeStateConfig:
        try:
            with (self.config_dir / "state_store.json").open(
                "r",
                encoding="utf-8",
            ) as handle:
                return RuntimeStateConfig.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_STATE_CONFIG_INVALID,
                f"invalid runtime state configuration: {exc}",
            ) from exc

    @staticmethod
    def database_path(config: RuntimeStateConfig) -> Path:
        return (
            Path(config.data_directory).resolve() / config.database
        ).resolve()
