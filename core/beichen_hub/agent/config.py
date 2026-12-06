from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    ValidationError,
    field_validator,
)


MAX_MODEL_OUTPUT_TOKENS = 32_000


class AgentConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    max_model_invocations: int = Field(default=-1, ge=-1)
    max_tool_calls: int = Field(default=-1, ge=-1)
    max_active_seconds: float = Field(default=86_400.0, gt=0)
    interaction_timeout_seconds: float = Field(default=900.0, gt=0)
    max_consecutive_failed_tool_batches: int = Field(default=3, ge=1)
    max_transcript_bytes: int = Field(default=16 * 1024 * 1024, ge=1024)
    max_context_tokens: int = Field(default=256_000, ge=2_048)
    max_model_output_tokens: int = Field(
        default=MAX_MODEL_OUTPUT_TOKENS, strict=True, ge=1, le=MAX_MODEL_OUTPUT_TOKENS,
    )
    # Retain the persisted field name; this is input-boundary slack, not an output limit.
    reserved_output_tokens: int = Field(default=2_000, ge=256)
    compaction_target_ratio: float = Field(default=0.75, gt=0.25, lt=1.0)
    publish_progress_candidates: bool = True
    tool_progress_notice_threshold: int = Field(default=15, ge=1)
    silent_tool_round_notice_threshold: int = Field(default=20, ge=1)
    public_progress_round_notice_threshold: int = Field(default=3, ge=1)
    planning_prompt_remaining_invocations: int = Field(default=3, ge=0)

    @field_validator("max_model_invocations", "max_tool_calls")
    @classmethod
    def _validate_positive_or_unlimited(cls, value: int) -> int:
        if value == 0:
            raise ValueError("round limits must be -1 or at least 1")
        return value

    @field_validator("reserved_output_tokens")
    @classmethod
    def _validate_context_reserve(cls, value: int, info) -> int:
        context_limit = info.data.get("max_context_tokens")
        if isinstance(context_limit, int) and value >= context_limit:
            raise ValueError("context boundary slack must fit inside the context window")
        return value


class AgentConfigError(RuntimeError):
    pass


class AgentConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> AgentConfig:
        path = self.config_dir / "agent.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            return AgentConfig.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise AgentConfigError(
                f"invalid Beichen Agent configuration: {exc}"
            ) from exc
