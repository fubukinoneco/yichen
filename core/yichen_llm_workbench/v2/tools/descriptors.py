from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping, Sequence
from enum import StrEnum
from typing import Any, Literal, Self

from jsonschema import Draft202012Validator
from pydantic import BaseModel, Field, JsonValue, field_validator, model_validator

from ..contracts import (
    WorkbenchV2Contract,
    _cached_immutable_digest,
    _freeze_json_containers,
    canonical_json_bytes,
)


TOOL_DESCRIPTOR_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SHA256_PATTERN = r"^[0-9a-f]{64}$"


def _tool_json_ready(value: object) -> JsonValue:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if isinstance(value, Mapping):
        return {
            str(key): _tool_json_ready(item)
            for key, item in value.items()
        }
    if isinstance(value, Sequence) and not isinstance(
        value,
        (str, bytes, bytearray),
    ):
        return [_tool_json_ready(item) for item in value]
    if isinstance(value, StrEnum):
        return value.value
    if value is None or isinstance(value, (str, bool, int, float)):
        return value
    raise TypeError(f"value is not canonical tool JSON: {type(value).__name__}")


def canonical_tool_sha256(value: object) -> str:
    return _cached_immutable_digest(
        value,
        "tool",
        lambda: hashlib.sha256(
            canonical_json_bytes(_freeze_json_containers(_tool_json_ready(value)))
        ).hexdigest(),
    )


canonical_sha256 = canonical_tool_sha256


class ToolSourceKind(StrEnum):
    COMMON = "common"
    SKILL = "skill"
    MCP = "mcp"
    TOOL_PACKAGE = "tool_package"


class ToolAvailabilityState(StrEnum):
    AVAILABLE = "available"
    DEGRADED = "degraded"
    UNAVAILABLE = "unavailable"
    DORMANT = "dormant"


class ToolEffectClass(StrEnum):
    READ_ONLY = "read_only"
    WORKBENCH_STATE = "workbench_state"
    EXTERNAL_EFFECT = "external_effect"


class ToolIdempotencySemantics(StrEnum):
    IDEMPOTENT = "idempotent"
    IDEMPOTENT_WITH_KEY = "idempotent_with_key"
    QUERY_BEFORE_RETRY = "query_before_retry"
    NON_REPLAYABLE = "non_replayable"


class ToolCancellationSemantics(StrEnum):
    COOPERATIVE = "cooperative"
    HOST_MANAGED = "host_managed"
    NOT_SUPPORTED = "not_supported"


class ToolHealthSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_DESCRIPTOR_SCHEMA_VERSION
    state: ToolAvailabilityState
    health_revision: int = Field(ge=1)
    checked_at_unix_ms: int = Field(ge=0)
    reason_code: str | None = Field(default=None, min_length=1, max_length=192)
    health_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_health(self) -> Self:
        if self.state is ToolAvailabilityState.AVAILABLE:
            if self.reason_code is not None:
                raise ValueError("available tool health cannot carry a failure reason")
        elif self.reason_code is None:
            raise ValueError("non-available tool health requires a reason code")
        unsigned = self.model_dump(mode="json", exclude={"health_sha256"})
        if canonical_sha256(unsigned) != self.health_sha256:
            raise ValueError("tool health digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": TOOL_DESCRIPTOR_SCHEMA_VERSION,
            **values,
        }
        payload["health_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ToolOriginDescriptor(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_DESCRIPTOR_SCHEMA_VERSION
    source_kind: ToolSourceKind
    origin_ref: str = Field(min_length=1, max_length=192)
    origin_authority_ref: str = Field(min_length=1, max_length=192)
    execution_authority_ref: str = Field(min_length=1, max_length=192)
    package_id: str | None = Field(default=None, min_length=1, max_length=128)
    package_version: int | None = Field(default=None, ge=1)
    package_digest: str | None = Field(default=None, pattern=SHA256_PATTERN)
    package_handler_ref: str | None = Field(
        default=None, min_length=1, max_length=256
    )
    package_host_operation: str | None = Field(
        default=None, min_length=1, max_length=256
    )
    mcp_server_ref: str | None = Field(default=None, min_length=1, max_length=192)
    mcp_configuration_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )
    skill_ref: str | None = Field(default=None, min_length=1, max_length=192)
    delegated_descriptor_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    managed_asset_refs: tuple[str, ...] = Field(default=(), max_length=128)
    origin_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_origin(self) -> Self:
        package_fields = (
            self.package_id,
            self.package_version,
            self.package_digest,
            self.package_handler_ref,
            self.package_host_operation,
        )
        mcp_fields = (self.mcp_server_ref, self.mcp_configuration_sha256)
        skill_fields = (self.skill_ref, self.delegated_descriptor_ref)
        if self.source_kind is ToolSourceKind.TOOL_PACKAGE:
            if any(value is None for value in package_fields):
                raise ValueError("Tool Package origin is incomplete")
            if any(value is not None for value in (*mcp_fields, *skill_fields)):
                raise ValueError("Tool Package origin cannot carry MCP/Skill authority")
        elif self.source_kind is ToolSourceKind.MCP:
            if any(value is None for value in mcp_fields):
                raise ValueError("MCP origin is incomplete")
            if any(value is not None for value in (*package_fields, *skill_fields)):
                raise ValueError("MCP origin cannot carry package/Skill authority")
        elif self.source_kind is ToolSourceKind.SKILL:
            if any(value is None for value in skill_fields):
                raise ValueError("Skill origin must delegate to a frozen descriptor")
            if any(value is not None for value in (*package_fields, *mcp_fields)):
                raise ValueError("Skill origin cannot carry package/MCP authority")
        elif any(value is not None for value in (*package_fields, *mcp_fields, *skill_fields)):
            raise ValueError("common tool origin cannot carry foreign authority")
        if tuple(sorted(set(self.managed_asset_refs))) != self.managed_asset_refs:
            raise ValueError("managed asset refs must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"origin_sha256"})
        if canonical_sha256(unsigned) != self.origin_sha256:
            raise ValueError("tool origin digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": TOOL_DESCRIPTOR_SCHEMA_VERSION,
            **values,
        }
        payload["origin_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ToolSecurityDescriptor(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_DESCRIPTOR_SCHEMA_VERSION
    authorization_policy_ref: str = Field(min_length=1, max_length=192)
    permission_authority_ref: str = Field(min_length=1, max_length=192)
    permission_refs: tuple[str, ...] = Field(default=(), max_length=128)
    sandbox_policy_ref: str = Field(min_length=1, max_length=192)
    network_policy_ref: str = Field(min_length=1, max_length=192)
    credential_authority_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    secret_material_visible_to_model: Literal[False] = False
    security_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_security(self) -> Self:
        if tuple(sorted(set(self.permission_refs))) != self.permission_refs:
            raise ValueError("tool permissions must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"security_sha256"})
        if canonical_sha256(unsigned) != self.security_sha256:
            raise ValueError("tool security digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": TOOL_DESCRIPTOR_SCHEMA_VERSION,
            **values,
        }
        payload["security_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class UnifiedToolDescriptor(WorkbenchV2Contract):
    """Immutable execution descriptor; display names are never lookup keys."""

    schema_version: Literal["1.0"] = TOOL_DESCRIPTOR_SCHEMA_VERSION
    descriptor_ref: str = Field(min_length=1, max_length=192)
    descriptor_version: int = Field(ge=1)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    origin: ToolOriginDescriptor
    input_schema: dict[str, JsonValue]
    output_schema: dict[str, JsonValue]
    security: ToolSecurityDescriptor
    effect_class: ToolEffectClass
    idempotency_semantics: ToolIdempotencySemantics
    concurrency_class_ref: str = Field(min_length=1, max_length=192)
    cost_class_ref: str = Field(min_length=1, max_length=192)
    rate_scope_ref: str = Field(min_length=1, max_length=192)
    retry_policy_ref: str = Field(min_length=1, max_length=192)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    cancellation_semantics: ToolCancellationSemantics
    output_projector_ref: str = Field(min_length=1, max_length=192)
    output_projector_revision: int = Field(ge=1)
    required_capability_refs: tuple[str, ...] = Field(default=(), max_length=128)
    provided_capability_refs: tuple[str, ...] = Field(default=(), max_length=128)
    progressive_disclosure_tags: tuple[str, ...] = Field(default=(), max_length=128)
    health: ToolHealthSnapshot
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)

    @field_validator("input_schema", "output_schema", mode="before")
    @classmethod
    def validate_json_schema(cls, value: Any) -> Any:
        if not isinstance(value, Mapping):
            raise ValueError("tool JSON schema must be an object")
        value = dict(value)
        try:
            Draft202012Validator.check_schema(value)
            encoded = json.dumps(
                value,
                ensure_ascii=True,
                sort_keys=True,
                separators=(",", ":"),
                allow_nan=False,
            ).encode("utf-8")
        except (TypeError, ValueError) as error:
            raise ValueError("tool JSON schema is not canonical JSON") from error
        if len(encoded) > 256 * 1024:
            raise ValueError("tool JSON schema exceeds its management budget")
        return value

    @model_validator(mode="after")
    def validate_descriptor(self) -> Self:
        for values, label in (
            (self.required_capability_refs, "required capabilities"),
            (self.provided_capability_refs, "provided capabilities"),
            (self.progressive_disclosure_tags, "disclosure tags"),
        ):
            if tuple(sorted(set(values))) != values:
                raise ValueError(f"tool {label} must be sorted and unique")
        if self.origin.source_kind is ToolSourceKind.SKILL:
            raise ValueError(
                "Skill is a disclosure policy and cannot register a new executor"
            )
        unsigned = self.model_dump(mode="json", exclude={"descriptor_sha256"})
        if canonical_sha256(unsigned) != self.descriptor_sha256:
            raise ValueError("unified tool descriptor digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": TOOL_DESCRIPTOR_SCHEMA_VERSION,
            **values,
        }
        payload["descriptor_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)

    def validate_arguments(self, arguments: dict[str, JsonValue]) -> None:
        validator = Draft202012Validator(_tool_json_ready(self.input_schema))
        plain_arguments = _tool_json_ready(arguments)
        errors = sorted(
            validator.iter_errors(plain_arguments),
            key=lambda item: list(item.path),
        )
        if errors:
            first = errors[0]
            path = "/" + "/".join(str(item) for item in first.path)
            raise ValueError(f"tool arguments failed schema validation at {path}")

    @property
    def invocation_key(self) -> str:
        return self.descriptor_ref

    def canonical_bytes(self) -> bytes:
        return canonical_json_bytes(self)


__all__ = [
    "ToolAvailabilityState",
    "ToolCancellationSemantics",
    "ToolEffectClass",
    "ToolHealthSnapshot",
    "ToolIdempotencySemantics",
    "ToolOriginDescriptor",
    "ToolSecurityDescriptor",
    "ToolSourceKind",
    "UnifiedToolDescriptor",
    "canonical_tool_sha256",
]
