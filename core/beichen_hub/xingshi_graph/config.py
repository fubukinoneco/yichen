from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    ValidationError,
    model_validator,
    field_validator,
)

from ..errors import HUB_XINGSHI_CONFIG_INVALID, HubRuntimeError


class XingshiConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    data_directory: str = "./runtime_state/beichen_hub/xingshi_graph"
    trace_database: str = "full_trace.sqlite3"
    notebook_database: str = "notebook.sqlite3"
    system_event_directory: str = "system_events"
    system_event_retention_hours: int = Field(default=168, ge=1)
    system_event_cleanup_hour: int = Field(default=0, ge=0, le=23)
    prompt_snapshot_retention_days: int = Field(default=7, ge=1)
    compression_threshold_bytes: int = Field(default=4096, ge=0)
    busy_timeout_ms: int = Field(default=5000, ge=1)

    @field_validator("system_event_retention_hours", mode="before")
    @classmethod
    def normalize_legacy_retention(cls, value):
        if isinstance(value, bool) or not isinstance(value, int) or value < 1:
            raise ValueError("system event retention must be a positive integer")
        return 168

    @field_validator("system_event_cleanup_hour", mode="before")
    @classmethod
    def normalize_legacy_cleanup_hour(cls, value):
        if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 23:
            raise ValueError("system event cleanup hour must be an integer in 0..23")
        return 0

    @model_validator(mode="after")
    def validate_database_separation(self) -> "XingshiConfig":
        data_directory = Path(self.data_directory).resolve()
        trace_path = (data_directory / self.trace_database).resolve()
        notebook_path = (data_directory / self.notebook_database).resolve()
        if trace_path == notebook_path:
            raise ValueError(
                "the M01 full trace and Notebook must use different SQLite files"
            )
        return self


class XingshiConfigError(HubRuntimeError):
    def __init__(self, message: str) -> None:
        super().__init__(HUB_XINGSHI_CONFIG_INVALID, message)


class XingshiConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> XingshiConfig:
        path = self.config_dir / "xingshi_graph.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            return XingshiConfig.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise XingshiConfigError(
                f"invalid Xingshi Graph configuration: {exc}"
            ) from exc

    @staticmethod
    def resolve_data_directory(config: XingshiConfig) -> Path:
        return Path(config.data_directory).resolve()
