from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator


# Provider work is allowed five minutes.  The Hub keeps a small, bounded
# delivery margin so the LLM Core can publish its terminal event before the
# invocation is abandoned.
BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS = 305.0
# Temporarily keep logical model Runs globally serial while the multi-thread
# notebook/lifecycle contract is being corrected.
BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT = 1


class HubRuntimeConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    worker_threads: int = Field(default=1, ge=1)
    input_queue_size: int = Field(default=1000, ge=1)
    output_queue_size: int = Field(default=0, ge=0)
    coordinator_interval_seconds: float = Field(default=0.02, gt=0)
    graceful_shutdown_timeout_seconds: float = Field(default=10.0, ge=0)
    personality_switch_drain_timeout_seconds: float = Field(
        default=120.0,
        gt=0,
        le=3600,
    )
    response_publish_timeout_seconds: float = Field(default=1.0, ge=0)
    llm_event_poll_seconds: float = Field(default=0.05, gt=0)
    llm_invocation_timeout_seconds: float = Field(
        default=BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS,
        gt=0,
        le=BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS,
    )
    llm_event_history_limit: int = Field(default=100, ge=1)
    llm_orphan_history_limit: int = Field(default=100, ge=1)

    @field_validator("worker_threads")
    @classmethod
    def cap_logical_run_workers(cls, value: int) -> int:
        return min(value, BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT)


class HubConfigError(RuntimeError):
    pass


class HubConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load_runtime(self) -> HubRuntimeConfig:
        path = self.config_dir / "runtime.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            return HubRuntimeConfig.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise HubConfigError(
                f"invalid Beichen Hub runtime configuration: {exc}"
            ) from exc
