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
    model_validator,
)

from ..contracts import PromptModuleId


DEFAULT_MODULE_ORDER = [
    PromptModuleId.PERSONALITY,
    PromptModuleId.FRAMEWORK,
    PromptModuleId.PERMISSION,
    PromptModuleId.TOOL_NAVIGATION,
    PromptModuleId.MEMORY_CONTEXT,
    PromptModuleId.TASK_CONTEXT,
    PromptModuleId.OUTPUT_PROTOCOL,
]


class PromptingConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    module_order: list[PromptModuleId] = Field(
        default_factory=lambda: list(DEFAULT_MODULE_ORDER)
    )
    max_context_fragments: int = Field(default=64, ge=0)
    max_context_characters: int = Field(default=2_097_152, ge=0)
    max_personality_characters: int = Field(default=131_072, ge=1)
    max_work_mode_prompt_characters: int = Field(default=131_072, ge=1)

    @field_validator("module_order", mode="before")
    @classmethod
    def remove_retired_registry_module(cls, value: object) -> object:
        if isinstance(value, (list, tuple)):
            return [
                item for item in value
                if item != PromptModuleId.CAPABILITY_REGISTRY
            ]
        return value

    @model_validator(mode="after")
    def validate_module_order(self) -> "PromptingConfig":
        expected = set(DEFAULT_MODULE_ORDER)
        actual = set(self.module_order)
        if actual != expected or len(self.module_order) != len(expected):
            raise ValueError(
                "module_order must contain every prompt module exactly once"
            )
        return self


class PromptConfigError(RuntimeError):
    pass


class PromptConfigStore:
    def __init__(self, config_dir: str | Path | None = None) -> None:
        self.config_dir = Path(
            config_dir or Path(__file__).with_name("config")
        ).resolve()

    def load(self) -> PromptingConfig:
        path = self.config_dir / "prompting.json"
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            return PromptingConfig.model_validate(payload)
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise PromptConfigError(
                f"invalid Beichen prompt configuration: {exc}"
            ) from exc
