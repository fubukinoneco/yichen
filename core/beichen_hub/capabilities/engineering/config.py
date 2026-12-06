from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from ...errors import HUB_ENGINEERING_CONFIG_INVALID, HubRuntimeError


def default_project_root() -> Path:
    return Path(__file__).resolve().parents[4]


class EngineeringConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    workspace_directory: str = "runtime_state/beichen_hub/workspace"
    max_read_bytes: int = Field(
        default=256 * 1024,
        ge=1024,
        le=256 * 1024,
    )
    max_write_bytes: int = Field(
        default=512 * 1024,
        ge=1024,
        le=512 * 1024,
    )
    max_process_output_bytes: int = Field(
        default=512 * 1024,
        ge=1024,
        le=512 * 1024,
    )
    max_search_file_bytes: int = Field(default=2 * 1024 * 1024, ge=1024)
    max_directory_entries: int = Field(default=500, ge=1, le=10000)
    max_search_entries: int = Field(default=20000, ge=1, le=100000)
    max_search_files: int = Field(default=5000, ge=1, le=100000)
    max_search_matches: int = Field(default=500, ge=1, le=10000)
    max_search_line_characters: int = Field(default=2000, ge=80, le=20000)
    max_search_output_bytes: int = Field(
        default=512 * 1024,
        ge=1024,
        le=512 * 1024,
    )
    process_poll_seconds: float = Field(default=0.05, gt=0, le=1)
    command_timeout_seconds: float = Field(default=30.0, gt=0)
    test_timeout_seconds: float = Field(default=180.0, gt=0)
    full_test_timeout_seconds: float = Field(default=600.0, gt=0)
    excluded_directory_names: tuple[str, ...] = (
        ".git",
        ".mypy_cache",
        ".pytest_cache",
        ".ruff_cache",
        "__pycache__",
        "artifacts",
        "build",
        "dist",
        "logs",
        "runtime_state",
        "runtime_traces",
    )
    managed_state_directory: str = "runtime_state/beichen_hub"
    sensitive_write_globs: tuple[str, ...] = (
        "core/llm_core/config/channels.json",
        "**/.env",
        "**/.env.*",
        "**/channels.json",
        "**/*api*config*",
        "**/*api_key*",
        "**/*apikey*",
        "**/*credential*",
        "**/*secret*",
        "**/*token*",
    )


class EngineeringConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> EngineeringConfig:
        path = self.config_dir / "engineering.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                return EngineeringConfig.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubRuntimeError(
                HUB_ENGINEERING_CONFIG_INVALID,
                "The engineering capability configuration is invalid.",
            ) from exc
