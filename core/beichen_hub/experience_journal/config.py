from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator
from pydantic import model_validator

from ..errors import HubRuntimeError
from .errors import HUB_EXPERIENCE_CONFIG_INVALID


class ExperienceJournalConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    data_directory: str = "./runtime_state/beichen_hub"
    database: str = "experience_journal.sqlite3"
    busy_timeout_ms: int = Field(default=5000, ge=1)
    compression_threshold_bytes: int = Field(default=4096, ge=0)
    max_inline_payload_bytes: int = Field(default=1_048_576, ge=4096)
    # The legacy inline limit is a physical record budget, not a text limit.
    max_logical_payload_bytes: int = Field(default=16 * 1024 * 1024, ge=4096)
    max_source_page_bytes: int = Field(default=3 * 1024 * 1024, ge=4096, le=3 * 1024 * 1024)
    max_batch_size: int = Field(default=64, ge=1, le=1024)
    default_page_size: int = Field(default=100, ge=1, le=10_000)
    max_page_size: int = Field(default=500, ge=1, le=10_000)
    wal_autocheckpoint_pages: int = Field(default=1000, ge=1)
    graceful_stop_timeout_seconds: float = Field(default=15.0, gt=0, le=600)
    full_integrity_interval_seconds: int = Field(
        default=7 * 24 * 60 * 60,
        ge=0,
    )
    max_diagnostic_pages: int = Field(default=100, ge=1, le=10_000)

    @field_validator("data_directory")
    @classmethod
    def validate_data_directory(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("experience journal data_directory cannot be empty")
        return value

    @field_validator("database")
    @classmethod
    def validate_database_name(cls, value: str) -> str:
        path = Path(value)
        if (
            not value.strip()
            or path.name != value
            or value in {".", ".."}
            or path.suffix.casefold() not in {".sqlite", ".sqlite3", ".db"}
        ):
            raise ValueError(
                "experience journal database must be a local SQLite filename"
            )
        return value

    @model_validator(mode="after")
    def validate_page_sizes(self) -> "ExperienceJournalConfig":
        if self.default_page_size > self.max_page_size:
            raise ValueError("default_page_size cannot exceed max_page_size")
        if self.max_inline_payload_bytes > self.max_logical_payload_bytes:
            raise ValueError("physical payload budget cannot exceed logical payload budget")
        return self


class ExperienceJournalConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> ExperienceJournalConfig:
        try:
            with (self.config_dir / "experience_journal.json").open(
                "r",
                encoding="utf-8",
            ) as handle:
                return ExperienceJournalConfig.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CONFIG_INVALID,
                f"invalid experience journal configuration: {exc}",
            ) from exc

    @staticmethod
    def database_path(config: ExperienceJournalConfig) -> Path:
        return (Path(config.data_directory).resolve() / config.database).resolve()

    @staticmethod
    def shutdown_manifest_path(config: ExperienceJournalConfig) -> Path:
        database = ExperienceJournalConfigStore.database_path(config)
        return database.with_name(f"{database.name}.shutdown.json")

