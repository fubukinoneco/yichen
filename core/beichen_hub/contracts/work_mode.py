from __future__ import annotations

from enum import StrEnum
import base64
import binascii
import re
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator
from pydantic_core import PydanticCustomError

from .common import ContractModel


WORK_MODE_SWITCH_ACTION = "beichen.switch_work_mode"


class CapabilityKind(StrEnum):
    TOOL = "tool"
    PLUGIN = "plugin"
    SKILL = "skill"


class CapabilitySwitches(ContractModel):
    default_enabled: bool = True
    overrides: dict[str, bool] = Field(default_factory=dict)

    @field_validator("overrides")
    @classmethod
    def validate_overrides(cls, value: dict[str, bool]) -> dict[str, bool]:
        if any(not name.strip() for name in value):
            raise ValueError("capability override names cannot be empty")
        return value

    def allows(self, capability_name: str) -> bool:
        return self.overrides.get(capability_name, self.default_enabled)


class WorkModeDefinition(ContractModel):
    mode_id: int = Field(ge=1)
    title: str = Field(min_length=1, max_length=128)
    prompt: str = Field(default="", max_length=32768)
    tools: CapabilitySwitches = Field(default_factory=CapabilitySwitches)
    plugins: CapabilitySwitches = Field(default_factory=CapabilitySwitches)
    skills: CapabilitySwitches = Field(default_factory=CapabilitySwitches)

    def allows(
        self,
        kind: CapabilityKind,
        capability_name: str,
    ) -> bool:
        switches = {
            CapabilityKind.TOOL: self.tools,
            CapabilityKind.PLUGIN: self.plugins,
            CapabilityKind.SKILL: self.skills,
        }[kind]
        return switches.allows(capability_name)


class PersonaAppearance(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    ai_name: str = Field(min_length=1, max_length=32, strict=True)
    avatar_data_url: str | None = Field(default=None, max_length=2_000_000, strict=True)

    @field_validator("ai_name")
    @classmethod
    def validate_name(cls, value: str) -> str:
        if not value.strip() or value != value.strip():
            raise ValueError("AI name must be nonblank and trimmed")
        return value

    @field_validator("avatar_data_url")
    @classmethod
    def validate_avatar(cls, value: str | None) -> str | None:
        if value is None:
            return None
        match = re.fullmatch(r"data:image/[A-Za-z0-9.+-]+;base64,(.*)", value)
        if match is None:
            raise PydanticCustomError("avatar_data_url_invalid", "Avatar must be an image data URL")
        try:
            decoded = base64.b64decode(match.group(1), validate=True)
        except (ValueError, binascii.Error) as error:
            raise PydanticCustomError("avatar_base64_invalid", "Avatar base64 is invalid") from error
        if not decoded:
            raise PydanticCustomError("avatar_base64_invalid", "Avatar image is empty")
        if len(decoded) > 1024 * 1024:
            raise PydanticCustomError("avatar_too_large", "Avatar must not exceed 1 MiB")
        return value


class PersonaState(ContractModel):
    appearance: PersonaAppearance | None = None
    personality: str = Field(default="", max_length=32768)
    work_modes: list[WorkModeDefinition] = Field(
        default_factory=lambda: [
            WorkModeDefinition(mode_id=1, title="日常模式")
        ]
    )
    active_work_modes: dict[str, int] = Field(default_factory=dict)

    @field_validator("active_work_modes")
    @classmethod
    def validate_scope_keys(cls, value: dict[str, int]) -> dict[str, int]:
        if any(not key.strip() for key in value):
            raise ValueError("work mode scope keys cannot be empty")
        return value

    @model_validator(mode="after")
    def validate_modes(self) -> "PersonaState":
        ids = [mode.mode_id for mode in self.work_modes]
        if len(ids) != len(set(ids)):
            raise ValueError("work mode IDs must be unique")
        if 1 not in ids:
            raise ValueError("work mode 1 must always exist")
        known = set(ids)
        if any(mode_id not in known for mode_id in self.active_work_modes.values()):
            raise ValueError("active work mode references an unknown mode")
        return self


class WorkModeSelectionSource(StrEnum):
    DEFAULT = "default"
    SESSION = "session"
    EXPLICIT_EVENT = "explicit_event"
    LLM_ACTION = "llm_action"
    USER_ACTION = "user_action"


class ResolvedWorkMode(ContractModel):
    scope_key: str = Field(min_length=1)
    definition: WorkModeDefinition
    source: WorkModeSelectionSource


class WorkModeSwitchDirective(ContractModel):
    kind: Literal["switch_work_mode"] = "switch_work_mode"
    mode_id: int = Field(ge=1)
