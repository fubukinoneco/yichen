from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from .contracts import BudgetDimension


class ResponsibilityConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    initial_model_invocations: int = Field(default=8, ge=1)
    initial_model_input_tokens: int = Field(default=1_000_000, ge=1)
    initial_model_output_tokens: int = Field(default=250_000, ge=1)
    initial_tool_calls: int = Field(default=24, ge=1)
    initial_tool_active_milliseconds: int = Field(default=720_000, ge=1_000)
    initial_active_milliseconds: int = Field(default=600_000, ge=1_000)
    initial_retries: int = Field(default=2, ge=0)
    initial_proactive_contacts: int = Field(default=1, ge=0)
    renewal_model_invocations: int = Field(default=8, ge=1)
    renewal_model_input_tokens: int = Field(default=1_000_000, ge=1)
    renewal_model_output_tokens: int = Field(default=250_000, ge=1)
    renewal_tool_calls: int = Field(default=24, ge=1)
    renewal_tool_active_milliseconds: int = Field(default=720_000, ge=1_000)
    renewal_active_milliseconds: int = Field(default=600_000, ge=1_000)
    renewal_retries: int = Field(default=2, ge=0)
    renewal_proactive_contacts: int = Field(default=1, ge=0)
    no_progress_review_windows: int = Field(default=3, ge=1)
    max_checkpoint_utf8_bytes: int = Field(
        default=32_768,
        ge=1_024,
        le=262_144,
    )
    max_summary_chars: int = Field(default=4_096, ge=256, le=4_096)
    max_checkpoint_items: int = Field(default=64, ge=1, le=64)
    max_evidence_references: int = Field(default=64, ge=1, le=64)
    max_effect_references: int = Field(default=64, ge=1, le=64)
    default_page_size: int = Field(default=50, ge=1, le=500)
    max_page_size: int = Field(default=200, ge=1, le=1_000)
    max_command_payload_bytes: int = Field(default=256 * 1024, ge=4_096)
    crash_loop_fuse_count: int = Field(default=3, ge=1)
    default_hard_limits: dict[BudgetDimension, int] = Field(default_factory=dict)
    default_wait_review_milliseconds: int | None = Field(
        default=86_400_000,
        ge=1_000,
    )

    @model_validator(mode="after")
    def validate_page_bounds(self) -> "ResponsibilityConfig":
        if self.default_page_size > self.max_page_size:
            raise ValueError("default page size cannot exceed the maximum")
        if any(
            isinstance(amount, bool) or amount < 0
            for amount in self.default_hard_limits.values()
        ):
            raise ValueError("default hard limits must be non-negative integers")
        return self

    def initial_grant(self) -> dict[str, int]:
        return {
            "model_invocations": self.initial_model_invocations,
            "model_input_tokens": self.initial_model_input_tokens,
            "model_output_tokens": self.initial_model_output_tokens,
            "tool_calls": self.initial_tool_calls,
            "tool_active_milliseconds": self.initial_tool_active_milliseconds,
            "active_milliseconds": self.initial_active_milliseconds,
            "retries": self.initial_retries,
            "proactive_contacts": self.initial_proactive_contacts,
        }

    def renewal_grant(self) -> dict[str, int]:
        return {
            "model_invocations": self.renewal_model_invocations,
            "model_input_tokens": self.renewal_model_input_tokens,
            "model_output_tokens": self.renewal_model_output_tokens,
            "tool_calls": self.renewal_tool_calls,
            "tool_active_milliseconds": self.renewal_tool_active_milliseconds,
            "active_milliseconds": self.renewal_active_milliseconds,
            "retries": self.renewal_retries,
            "proactive_contacts": self.renewal_proactive_contacts,
        }


class ResponsibilityConfigError(RuntimeError):
    pass


class ResponsibilityConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> ResponsibilityConfig:
        path = self.config_dir / "responsibility.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                return ResponsibilityConfig.model_validate(json.load(handle))
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise ResponsibilityConfigError(
                f"invalid Beichen responsibility configuration: {exc}"
            ) from exc
