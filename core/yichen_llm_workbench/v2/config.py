from __future__ import annotations

import json
import os
import re
import tempfile
import threading
from collections.abc import Callable, Mapping
from enum import StrEnum
from pathlib import Path
from types import MappingProxyType
from typing import Any, Literal, Self, TypeVar

from pydantic import BaseModel, ConfigDict, Field, field_validator

from .identity_contracts import DisplayLanguage, REFERENCE_PATTERN


WORKBENCH_V2_CONFIG_SCHEMA_VERSION: Literal["2.0"] = "2.0"
DEFAULT_ACTIVE_MAIN_SLOTS = 5
DEFAULT_CHILD_SLOTS_PER_MAIN = 3
DEFAULT_COMPRESSION_TARGET_TOKENS = 256_000
MAX_CONTEXT_WINDOW_TOKENS = 256_000
MIN_CONTEXT_WINDOW_TOKENS = 1

# These are parser/resource guards, not product concurrency limits. The effective
# limits are revisioned settings and may be moved in a later managed revision.
MAX_TECHNICAL_SLOT_VALUE = 1_000_000


def materialize_compression_target_tokens(value: int | None) -> int:
    """Resolve the managed default before a route snapshot is frozen."""

    if value is None:
        return DEFAULT_COMPRESSION_TARGET_TOKENS
    if (
        type(value) is not int
        or not MIN_CONTEXT_WINDOW_TOKENS <= value <= MAX_CONTEXT_WINDOW_TOKENS
    ):
        raise ConfigError("context window is outside the Workbench range")
    return value

MODEL_ROLES = (
    "chat",
    "vision",
    "embedding",
    "rerank",
    "image_generation",
    "video_generation",
    "speech_to_text",
    "text_to_speech",
)

ROLE_OPERATIONS = MappingProxyType(
    {
        "chat": "chat",
        "vision": "chat",
        "embedding": "embedding",
        "rerank": "rerank",
        "image_generation": "image_generation",
        "video_generation": "video_generation",
        "speech_to_text": "speech_to_text",
        "text_to_speech": "text_to_speech",
    }
)


class ConfigError(RuntimeError):
    pass


class SettingEffectCategory(StrEnum):
    NEXT_TASK = "next-task"
    NEXT_ACQUISITION = "next-acquisition"
    NEXT_CALL = "next-call"
    IMMEDIATE_REVOKE = "immediate-revoke"
    PROJECTION_ONLY = "projection-only"


class ChildModelSelectionPolicy(StrEnum):
    MAIN_AGENT_CHOICE = "main-agent-choice"
    CONTROLLER_PREFERRED_ORDER = "controller-preferred-order"


SETTING_EFFECTS = MappingProxyType(
    {
        "default_main_model_ref": SettingEffectCategory.NEXT_TASK,
        "default_approval_model_ref": SettingEffectCategory.NEXT_CALL,
        "role_default_model_refs": SettingEffectCategory.NEXT_TASK,
        "allowed_child_model_refs": SettingEffectCategory.NEXT_TASK,
        "child_model_selection_policy": SettingEffectCategory.NEXT_TASK,
        "default_reasoning_option_ref": SettingEffectCategory.NEXT_TASK,
        "active_main_slots": SettingEffectCategory.NEXT_ACQUISITION,
        "child_slots_per_main": SettingEffectCategory.NEXT_ACQUISITION,
        "compression_target_tokens": SettingEffectCategory.NEXT_TASK,
        "agent_name_display_locale": SettingEffectCategory.PROJECTION_ONLY,
    }
)


class StrictConfigModel(BaseModel):
    model_config = ConfigDict(
        extra="forbid",
        frozen=True,
        strict=True,
        validate_default=True,
    )

    def model_copy(
        self,
        *,
        update: Mapping[str, Any] | None = None,
        deep: bool = False,
    ) -> Self:
        del deep
        payload = self.model_dump(mode="json", round_trip=True)
        if update:
            payload.update(
                {key: _json_compatible(value) for key, value in update.items()}
            )
        return validate_json_value(type(self), payload)


def _json_compatible(value: Any) -> Any:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json", round_trip=True)
    if isinstance(value, Mapping):
        return {
            key: _json_compatible(nested)
            for key, nested in value.items()
        }
    if isinstance(value, (list, tuple)):
        return [_json_compatible(nested) for nested in value]
    return value


class RoleModelDefaults(StrictConfigModel):
    chat: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    vision: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    embedding: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    rerank: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    image_generation: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    video_generation: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    speech_to_text: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    text_to_speech: str | None = Field(default=None, pattern=REFERENCE_PATTERN)

    def for_role(self, role: str) -> str | None:
        if role not in MODEL_ROLES:
            raise ConfigError(f"unsupported workbench model role: {role}")
        return getattr(self, role)

    def as_mapping(self) -> Mapping[str, str | None]:
        return MappingProxyType(
            {role: getattr(self, role) for role in MODEL_ROLES}
        )


class WorkbenchV2Settings(StrictConfigModel):
    schema_version: Literal["2.0"] = WORKBENCH_V2_CONFIG_SCHEMA_VERSION
    revision: int = Field(default=1, ge=1, strict=True)
    default_main_model_ref: str | None = Field(
        default=None,
        pattern=REFERENCE_PATTERN,
    )
    default_approval_model_ref: str | None = Field(
        default=None, pattern=REFERENCE_PATTERN, exclude_if=lambda value: value is None,
    )
    role_default_model_refs: RoleModelDefaults = Field(
        default_factory=RoleModelDefaults
    )
    allowed_child_model_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    child_model_selection_policy: ChildModelSelectionPolicy = (
        ChildModelSelectionPolicy.MAIN_AGENT_CHOICE
    )
    default_reasoning_option_ref: str = Field(
        default="reasoning.standard",
        pattern=REFERENCE_PATTERN,
    )
    active_main_slots: int = Field(
        default=DEFAULT_ACTIVE_MAIN_SLOTS,
        ge=1,
        le=MAX_TECHNICAL_SLOT_VALUE,
        strict=True,
    )
    child_slots_per_main: int = Field(
        default=DEFAULT_CHILD_SLOTS_PER_MAIN,
        ge=0,
        le=MAX_TECHNICAL_SLOT_VALUE,
        strict=True,
    )
    compression_target_tokens: int = Field(
        default=DEFAULT_COMPRESSION_TARGET_TOKENS,
        ge=MIN_CONTEXT_WINDOW_TOKENS,
        le=MAX_CONTEXT_WINDOW_TOKENS,
        strict=True,
    )
    agent_name_display_locale: DisplayLanguage = DisplayLanguage.ZH_CN

    @field_validator("allowed_child_model_refs")
    @classmethod
    def validate_child_refs(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if len(value) != len(set(value)):
            raise ValueError("allowed_child_model_refs must be unique")
        for reference in value:
            if re.fullmatch(REFERENCE_PATTERN, reference) is None:
                raise ValueError("allowed_child_model_refs contains an invalid reference")
        return value


LegacyRouteResolver = Callable[[str, str], str | None]


def migrate_legacy_settings(
    payload: Mapping[str, Any],
    *,
    route_resolver: LegacyRouteResolver | None = None,
) -> WorkbenchV2Settings:
    """Project a v1 settings document without preserving fixed-call semantics."""

    if not isinstance(payload, Mapping):
        raise ConfigError("legacy workbench settings must be an object")
    schema_version = payload.get("schema_version")
    if schema_version not in {1, "1", "1.0"}:
        raise ConfigError("unsupported legacy workbench settings schema")

    resolver = route_resolver or (lambda _channel_id, _model_id: None)

    def resolve_route(value: Any) -> str | None:
        if value is None:
            return None
        if not isinstance(value, Mapping) or set(value) != {"channel_id", "model_id"}:
            raise ConfigError("legacy workbench route has an invalid shape")
        channel_id = value.get("channel_id")
        model_id = value.get("model_id")
        if not isinstance(channel_id, str) or not channel_id:
            raise ConfigError("legacy workbench route has an invalid channel_id")
        if not isinstance(model_id, str) or not model_id:
            raise ConfigError("legacy workbench route has an invalid model_id")
        return resolver(channel_id, model_id)

    default_main = resolve_route(payload.get("default_chat_route"))
    role_payload = payload.get("roles", {})
    if role_payload is None:
        role_payload = {}
    if not isinstance(role_payload, Mapping):
        raise ConfigError("legacy workbench role routes must be an object")
    unknown_roles = set(role_payload) - set(MODEL_ROLES)
    if unknown_roles:
        raise ConfigError(
            "legacy workbench settings contain unsupported model roles: "
            + ", ".join(sorted(str(role) for role in unknown_roles))
        )

    resolved_roles: dict[str, str | None] = {}
    for role in MODEL_ROLES:
        value = role_payload.get(role)
        if role == "chat" and value is None:
            resolved_roles[role] = default_main
        else:
            resolved_roles[role] = resolve_route(value)

    return validate_json_value(
        WorkbenchV2Settings,
        {
            "schema_version": WORKBENCH_V2_CONFIG_SCHEMA_VERSION,
            "revision": 1,
            "default_main_model_ref": default_main,
            "role_default_model_refs": resolved_roles,
            "allowed_child_model_refs": [],
            "child_model_selection_policy": (
                ChildModelSelectionPolicy.MAIN_AGENT_CHOICE.value
            ),
            "default_reasoning_option_ref": "reasoning.standard",
            "active_main_slots": DEFAULT_ACTIVE_MAIN_SLOTS,
            "child_slots_per_main": DEFAULT_CHILD_SLOTS_PER_MAIN,
            "compression_target_tokens": DEFAULT_COMPRESSION_TARGET_TOKENS,
            "agent_name_display_locale": DisplayLanguage.ZH_CN.value,
        },
    )


ModelT = TypeVar("ModelT", bound=BaseModel)


def validate_json_value(model: type[ModelT], value: Any) -> ModelT:
    try:
        payload = json.dumps(
            value,
            ensure_ascii=False,
            separators=(",", ":"),
            allow_nan=False,
        )
        return model.model_validate_json(payload)
    except (TypeError, ValueError) as error:
        raise ConfigError(f"invalid {model.__name__} document") from error


def read_json_object(path: Path) -> dict[str, Any]:
    try:
        with path.open("r", encoding="utf-8") as handle:
            value = json.load(handle)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        raise ConfigError(f"invalid workbench configuration file: {path.name}") from error
    if not isinstance(value, dict):
        raise ConfigError(f"workbench configuration root must be an object: {path.name}")
    return value


def atomic_write_json(path: Path, value: Mapping[str, Any]) -> None:
    try:
        payload = (
            json.dumps(
                dict(value),
                ensure_ascii=False,
                indent=2,
                allow_nan=False,
            )
            + "\n"
        )
    except (TypeError, ValueError) as error:
        raise ConfigError(f"workbench configuration is not valid JSON: {path.name}") from error

    temporary_name: str | None = None
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            "w",
            encoding="utf-8",
            newline="\n",
            dir=path.parent,
            prefix=f".{path.name}.",
            suffix=".tmp",
            delete=False,
        ) as handle:
            temporary_name = handle.name
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        try:
            os.chmod(temporary_name, 0o600)
        except OSError:
            pass
        os.replace(temporary_name, path)
        _fsync_directory(path.parent)
    except OSError as error:
        if temporary_name is not None:
            Path(temporary_name).unlink(missing_ok=True)
        raise ConfigError(f"failed to save workbench configuration: {path.name}") from error


def _fsync_directory(path: Path) -> None:
    descriptor: int | None = None
    try:
        descriptor = os.open(path, os.O_RDONLY)
        os.fsync(descriptor)
    except OSError:
        # Windows does not provide a portable directory fsync. The file itself
        # has already been flushed before replace.
        pass
    finally:
        if descriptor is not None:
            os.close(descriptor)


_LOCK_REGISTRY_GUARD = threading.Lock()
_PATH_LOCKS: dict[Path, threading.RLock] = {}


def path_lock(path: Path) -> threading.RLock:
    resolved = path.resolve()
    with _LOCK_REGISTRY_GUARD:
        lock = _PATH_LOCKS.get(resolved)
        if lock is None:
            lock = threading.RLock()
            _PATH_LOCKS[resolved] = lock
        return lock


__all__ = [
    "DEFAULT_ACTIVE_MAIN_SLOTS",
    "DEFAULT_CHILD_SLOTS_PER_MAIN",
    "DEFAULT_COMPRESSION_TARGET_TOKENS",
    "MAX_CONTEXT_WINDOW_TOKENS",
    "MIN_CONTEXT_WINDOW_TOKENS",
    "MODEL_ROLES",
    "ROLE_OPERATIONS",
    "SETTING_EFFECTS",
    "WORKBENCH_V2_CONFIG_SCHEMA_VERSION",
    "ChildModelSelectionPolicy",
    "ConfigError",
    "LegacyRouteResolver",
    "RoleModelDefaults",
    "SettingEffectCategory",
    "StrictConfigModel",
    "WorkbenchV2Settings",
    "atomic_write_json",
    "migrate_legacy_settings",
    "materialize_compression_target_tokens",
    "path_lock",
    "read_json_object",
    "validate_json_value",
]
