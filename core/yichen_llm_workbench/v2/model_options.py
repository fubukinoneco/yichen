from __future__ import annotations

import hashlib
import json
import re
from enum import StrEnum
from pathlib import Path
from typing import Literal, Self

from pydantic import Field, field_validator, model_validator

from .config import ROLE_OPERATIONS, ConfigError, StrictConfigModel
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN


MODEL_OPTION_CATALOG_SCHEMA_VERSION: Literal["2.0"] = "2.0"
PRIVATE_ROUTE_IDENTIFIER_PATTERN = r"^[\x21-\x7e]{1,256}$"
CAPABILITY_PATTERN = r"^[a-z][a-z0-9_.:-]{0,95}$"
CHANNEL_CREDENTIAL_REF_PATTERN = (
    r"^credential\.workbench\.channel\.[0-9a-f]{32}$"
)


class ModelOptionError(ConfigError):
    pass


class ModelOptionNotFound(ModelOptionError):
    pass


class ModelOptionUnavailable(ModelOptionError):
    pass


class ModelOptionAmbiguous(ModelOptionError):
    pass


class ModelOperation(StrEnum):
    CHAT = "chat"
    EMBEDDING = "embedding"
    RERANK = "rerank"
    IMAGE_GENERATION = "image_generation"
    VIDEO_GENERATION = "video_generation"
    SPEECH_TO_TEXT = "speech_to_text"
    TEXT_TO_SPEECH = "text_to_speech"


class ModelHealth(StrEnum):
    HEALTHY = "healthy"
    DEGRADED = "degraded"
    UNKNOWN = "unknown"
    UNAVAILABLE = "unavailable"


class PrivateRouteBinding(StrictConfigModel):
    """Workbench-private provider topology frozen for one model call."""

    channel_id: str = Field(pattern=PRIVATE_ROUTE_IDENTIFIER_PATTERN, repr=False)
    provider_id: str = Field(pattern=PRIVATE_ROUTE_IDENTIFIER_PATTERN, repr=False)
    model_id: str = Field(pattern=PRIVATE_ROUTE_IDENTIFIER_PATTERN, repr=False)
    adapter_id: str = Field(pattern=PRIVATE_ROUTE_IDENTIFIER_PATTERN, repr=False)
    definition_fingerprint: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
        repr=False,
    )
    credential_ref: str | None = Field(
        default=None,
        pattern=CHANNEL_CREDENTIAL_REF_PATTERN,
        repr=False,
    )
    credential_generation: int = Field(default=0, ge=0, strict=True, repr=False)

    @model_validator(mode="after")
    def validate_credential_binding(self) -> Self:
        if self.credential_ref is None and self.credential_generation != 0:
            raise ValueError(
                "credential_generation requires a Workbench channel credential_ref"
            )
        return self

    def fingerprint(self) -> str:
        payload = json.dumps(
            self.model_dump(mode="json"),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        return hashlib.sha256(payload).hexdigest()


class ModelOption(StrictConfigModel):
    model_option_ref: str = Field(pattern=REFERENCE_PATTERN)
    display_name: str = Field(min_length=1, max_length=160)
    operations: tuple[ModelOperation, ...] = Field(min_length=1, max_length=16)
    capabilities: tuple[str, ...] = Field(default=(), max_length=128)
    enabled: bool
    health: ModelHealth
    fallback_model_option_refs: tuple[str, ...] = Field(default=(), max_length=32)
    private_route_binding: PrivateRouteBinding = Field(repr=False)

    @field_validator("display_name")
    @classmethod
    def validate_display_name(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("model option display_name must be non-blank and trimmed")
        if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
            raise ValueError("model option display_name contains control characters")
        return value

    @field_validator("capabilities")
    @classmethod
    def validate_capabilities(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if len(value) != len(set(value)):
            raise ValueError("model option capabilities must be unique")
        if any(re.fullmatch(CAPABILITY_PATTERN, item) is None for item in value):
            raise ValueError("model option contains an invalid capability")
        return value

    @model_validator(mode="after")
    def validate_option(self) -> Self:
        if len(self.operations) != len(set(self.operations)):
            raise ValueError("model option operations must be unique")
        if len(self.fallback_model_option_refs) != len(
            set(self.fallback_model_option_refs)
        ):
            raise ValueError("model option fallback references must be unique")
        if self.model_option_ref in self.fallback_model_option_refs:
            raise ValueError("model option cannot fall back to itself")
        return self

    @property
    def selectable(self) -> bool:
        return self.enabled and self.health in {
            ModelHealth.HEALTHY,
            ModelHealth.DEGRADED,
        }


class PublicModelOption(StrictConfigModel):
    model_option_ref: str = Field(pattern=REFERENCE_PATTERN)
    display_name: str = Field(min_length=1, max_length=160)
    operations: tuple[ModelOperation, ...]
    capabilities: tuple[str, ...]
    enabled: bool
    health: ModelHealth
    selectable: bool


class PublicModelOptionCatalog(StrictConfigModel):
    schema_version: Literal["2.0"] = MODEL_OPTION_CATALOG_SCHEMA_VERSION
    settings_revision: int = Field(ge=1, strict=True)
    catalog_revision: int = Field(ge=1, strict=True)
    options: tuple[PublicModelOption, ...]


class ResolvedModelOption(StrictConfigModel):
    model_option_ref: str = Field(pattern=REFERENCE_PATTERN)
    settings_revision: int = Field(ge=1, strict=True)
    catalog_revision: int = Field(ge=1, strict=True)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    private_route_binding: PrivateRouteBinding = Field(repr=False)
    fallback_model_option_refs: tuple[str, ...]


class ModelOptionCatalog(StrictConfigModel):
    schema_version: Literal["2.0"] = MODEL_OPTION_CATALOG_SCHEMA_VERSION
    catalog_revision: int = Field(default=1, ge=1, strict=True)
    catalog_version: str = Field(min_length=1, max_length=96)
    source: str = Field(min_length=1, max_length=256)
    options: tuple[ModelOption, ...] = Field(max_length=4_096)

    @field_validator("catalog_version", "source")
    @classmethod
    def validate_metadata(cls, value: str, info) -> str:
        if value != value.strip() or not value:
            raise ValueError(f"{info.field_name} must be non-blank and trimmed")
        return value

    @model_validator(mode="after")
    def validate_catalog(self) -> Self:
        references = [option.model_option_ref for option in self.options]
        if len(references) != len(set(references)):
            raise ValueError("model_option_ref must be unique")

        folded_names = [option.display_name.casefold() for option in self.options]
        if len(folded_names) != len(set(folded_names)):
            raise ValueError("model option display names must be case-insensitively unique")

        known = set(references)
        for option in self.options:
            missing = set(option.fallback_model_option_refs) - known
            if missing:
                raise ValueError("model option fallback references are not in this catalog")
        return self

    @classmethod
    def load(cls, path: str | Path) -> ModelOptionCatalog:
        try:
            return cls.model_validate_json(Path(path).read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            raise ModelOptionError("invalid model option catalog") from error

    def option(self, model_option_ref: str) -> ModelOption:
        option = next(
            (
                candidate
                for candidate in self.options
                if candidate.model_option_ref == model_option_ref
            ),
            None,
        )
        if option is None:
            raise ModelOptionNotFound("unknown model_option_ref")
        return option

    def ensure_configurable(
        self,
        model_option_ref: str,
        *,
        role: str | None = None,
        require_enabled: bool = True,
    ) -> ModelOption:
        option = self.option(model_option_ref)
        if require_enabled and not option.enabled:
            raise ModelOptionUnavailable("model_option_ref is disabled")
        if role is not None:
            operation_value = ROLE_OPERATIONS.get(role)
            if operation_value is None:
                raise ModelOptionError("unsupported workbench model role")
            operation = ModelOperation(operation_value)
            if operation not in option.operations:
                raise ModelOptionUnavailable("model_option_ref does not support the role")
            if role == "vision" and "vision_input" not in option.capabilities:
                raise ModelOptionUnavailable(
                    "model_option_ref does not support vision input"
                )
        return option

    def resolve(
        self,
        model_option_ref: str,
        *,
        settings_revision: int,
        require_available: bool = True,
    ) -> ResolvedModelOption:
        option = self.option(model_option_ref)
        if require_available and not option.selectable:
            raise ModelOptionUnavailable("model_option_ref is not currently selectable")
        return ResolvedModelOption(
            model_option_ref=option.model_option_ref,
            settings_revision=settings_revision,
            catalog_revision=self.catalog_revision,
            private_route_fingerprint=option.private_route_binding.fingerprint(),
            private_route_binding=option.private_route_binding,
            fallback_model_option_refs=option.fallback_model_option_refs,
        )

    def public_projection(self, *, settings_revision: int) -> PublicModelOptionCatalog:
        return PublicModelOptionCatalog(
            settings_revision=settings_revision,
            catalog_revision=self.catalog_revision,
            options=tuple(
                PublicModelOption(
                    model_option_ref=option.model_option_ref,
                    display_name=option.display_name,
                    operations=option.operations,
                    capabilities=option.capabilities,
                    enabled=option.enabled,
                    health=option.health,
                    selectable=option.selectable,
                )
                for option in self.options
            ),
        )

    def resolve_legacy_route(self, channel_id: str, model_id: str) -> str | None:
        matches = [
            option.model_option_ref
            for option in self.options
            if option.private_route_binding.channel_id == channel_id
            and option.private_route_binding.model_id == model_id
        ]
        if not matches:
            return None
        if len(matches) != 1:
            raise ModelOptionAmbiguous("legacy route maps to multiple model options")
        return matches[0]


__all__ = [
    "CHANNEL_CREDENTIAL_REF_PATTERN",
    "MODEL_OPTION_CATALOG_SCHEMA_VERSION",
    "ModelHealth",
    "ModelOperation",
    "ModelOption",
    "ModelOptionAmbiguous",
    "ModelOptionCatalog",
    "ModelOptionError",
    "ModelOptionNotFound",
    "ModelOptionUnavailable",
    "PrivateRouteBinding",
    "PublicModelOption",
    "PublicModelOptionCatalog",
    "ResolvedModelOption",
]
