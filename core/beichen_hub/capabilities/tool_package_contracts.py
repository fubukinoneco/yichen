"""Passive tool packages and the finite, composition-owned binding interface."""
from __future__ import annotations

import json
import keyword
from collections.abc import Mapping
from dataclasses import dataclass
from enum import StrEnum
from typing import Any, Literal, Protocol

from jsonschema import Draft202012Validator, SchemaError
from pydantic import Field, field_validator, model_validator

from ..contracts import (
    CapabilityAccessProfile, CapabilityFailurePolicy, CapabilitySideEffect,
    ControlMode, canonical_json_hash,
)
from ..contracts.common import ContractModel
from ..sequence_protocol.package_archive import (
    MAX_PACKAGE_FILES, material_path, validate_member_set,
)
from ..sequence_protocol.package_manifest import PackageMember, PackageRequirement
from .provider import CapabilityHandler, ToolExecutionContext


TOOL_DEFINITION_NAME = "tool.json"
TOOL_MANIFEST_NAME = "tool_manifest.json"
AUTHORED_PACKAGE_ID = "beichen.tools.authored"
AUTHORED_BEHAVIOR_PATH = ("创建、编辑与运行", "普通工具", "自建工具")


class ToolBindingKind(StrEnum):
    TOOL = "tool"
    SCRIPT = "script"
    MCP = "mcp"
    SKILL = "skill"
    PROTOCOL = "protocol"


class ToolBindingDependency(ContractModel):
    kind: Literal["tool", "protocol", "python_module", "runtime_program", "owner_runtime", "external_service"]
    ref_id: str = Field(min_length=1, max_length=256)
    version: str | None = Field(default=None, min_length=1, max_length=128)
    definition_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")

    @field_validator("ref_id", "version")
    @classmethod
    def check_public_ref(cls, value: str | None) -> str | None:
        if value is not None and (value != value.strip() or any(ord(c) < 32 for c in value)):
            raise ValueError("Dependency refs must be exact public identifiers")
        return value


class ToolBinding(ContractModel):
    kind: ToolBindingKind
    ref_id: str = Field(min_length=1, max_length=256)
    version: str | None = Field(default=None, min_length=1, max_length=128)
    definition_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    material_path: str | None = None
    runtime_profile: Literal["python_run_json_v1"] | None = None
    entrypoint: str | None = Field(default=None, pattern=r"^[A-Za-z_][A-Za-z0-9_]*$", max_length=128)
    dependencies: list[ToolBindingDependency] = Field(default_factory=list, max_length=128)

    @model_validator(mode="before")
    @classmethod
    def default_script_entrypoint(cls, value: Any) -> Any:
        if isinstance(value, dict) and value.get("kind") == ToolBindingKind.SCRIPT and "entrypoint" not in value:
            return {**value, "entrypoint": "run"}
        return value

    @field_validator("entrypoint")
    @classmethod
    def check_entrypoint(cls, value: str | None) -> str | None:
        if value is not None and keyword.iskeyword(value):
            raise ValueError("SCRIPT entrypoint must be a callable identifier, not a Python keyword")
        return value

    @field_validator("ref_id", "version")
    @classmethod
    def check_public_ref(cls, value: str | None) -> str | None:
        if value is not None and (value != value.strip() or any(ord(c) < 32 for c in value)
                                  or "/" in value or "\\" in value or ":" in value):
            raise ValueError("Bindings require exact owner identifiers, not paths, imports or commands")
        return value

    @field_validator("material_path")
    @classmethod
    def check_material_path(cls, value: str | None) -> str | None:
        if value is not None:
            value = material_path(value)
            if not value.startswith("materials/"):
                raise ValueError("Managed source material must be beneath materials/")
        return value

    @model_validator(mode="after")
    def check_binding(self) -> "ToolBinding":
        if self.kind == ToolBindingKind.TOOL and self.definition_hash is None:
            raise ValueError("TOOL requires the exact current definition hash, not a name or latest")
        if self.kind != ToolBindingKind.TOOL and self.version is None:
            raise ValueError("Non-TOOL bindings require an exact owner version")
        if self.kind == ToolBindingKind.SCRIPT:
            if (self.material_path is None or self.runtime_profile is None or self.entrypoint is None):
                raise ValueError("SCRIPT requires managed material, a declared callable and the JSON profile")
        elif self.kind == ToolBindingKind.SKILL:
            if self.runtime_profile is not None or self.entrypoint is not None:
                raise ValueError("SKILL cannot select a script execution profile")
            if self.material_path is not None and not self.material_path.endswith("/SKILL.md"):
                raise ValueError("Owned SKILL material must identify an exact managed SKILL.md anchor")
        elif any(value is not None for value in (self.material_path, self.runtime_profile, self.entrypoint)):
            raise ValueError("Only SCRIPT or SKILL may select a managed source material")
        keys = [(item.kind, item.ref_id) for item in self.dependencies]
        if len(keys) != len(set(keys)):
            raise ValueError("Dependencies must have unique exact identities")
        return self


def validate_object_schema(value: dict[str, Any]) -> dict[str, Any]:
    if value.get("type") != "object":
        raise ValueError("Tool input/output contracts must be object JSON Schemas")
    encoded = json.dumps(value, ensure_ascii=False, allow_nan=False).encode("utf-8")
    if len(encoded) > 64 * 1024:
        raise ValueError("Tool schema exceeds its byte budget")
    stack: list[tuple[Any, int]] = [(value, 0)]
    count = 0
    while stack:
        item, depth = stack.pop()
        count += 1
        if depth > 32 or count > 8192:
            raise ValueError("Tool schema exceeds its structural budget")
        if isinstance(item, dict):
            for key, child in item.items():
                if key in {"$ref", "$dynamicRef", "$recursiveRef"} and (
                    not isinstance(child, str) or not child.startswith("#")
                ):
                    raise ValueError("Tool schemas cannot resolve external references")
                if key == "$id" and child not in {None, ""}:
                    raise ValueError("Tool schemas cannot redirect reference resolution")
                stack.append((child, depth + 1))
        elif isinstance(item, list):
            stack.extend((child, depth + 1) for child in item)
    try:
        Draft202012Validator.check_schema(value)
    except SchemaError as exc:
        raise ValueError("Invalid tool object JSON Schema") from exc
    return value


class ToolPackageDefinition(ContractModel):
    package_id: str = Field(pattern=r"^user\.tools\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$", max_length=128)
    version: str = Field(min_length=1, max_length=128)
    llm_name: str = Field(pattern=r"^user_tool_[A-Za-z0-9_]+$", max_length=64)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=3072)
    input_schema: dict[str, Any]
    output_schema: dict[str, Any]
    binding: ToolBinding

    @field_validator("version")
    @classmethod
    def check_version(cls, value: str) -> str:
        if value != value.strip() or any(ord(c) < 32 for c in value):
            raise ValueError("Tool package versions are exact immutable strings")
        return value

    @field_validator("input_schema", "output_schema")
    @classmethod
    def check_schema(cls, value: dict[str, Any]) -> dict[str, Any]:
        return validate_object_schema(value)

    @model_validator(mode="after")
    def check_self_reference(self) -> "ToolPackageDefinition":
        if self.binding.kind == ToolBindingKind.TOOL and self.binding.ref_id == self.package_id:
            raise ValueError("A tool cannot bind to itself")
        from ..sequence_protocol.standard_skill_package import uses_standard_skill_namespace
        if uses_standard_skill_namespace(self.package_id) and self.binding.kind != ToolBindingKind.SKILL:
            raise ValueError("The standard Skill namespace cannot own other tool binding kinds")
        return self


class ToolPackageManifest(ContractModel):
    package_kind: Literal["tool_package"] = "tool_package"
    manifest_version: Literal[1] = 1
    package_id: str
    package_version: str
    definition_path: Literal["tool.json"] = TOOL_DEFINITION_NAME
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    members: list[PackageMember] = Field(max_length=MAX_PACKAGE_FILES)
    required_paths: list[str] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    missing_materials: list[str] = Field(default_factory=list, max_length=MAX_PACKAGE_FILES)
    requirements: list[PackageRequirement] = Field(default_factory=list, max_length=128)
    content_complete: bool
    runtime_dependencies_verified: Literal[False] = False
    import_state: Literal["inert"] = "inert"
    manifest_hash: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def check_manifest(self) -> "ToolPackageManifest":
        paths = [item.path for item in self.members]
        validate_member_set(paths)
        validate_member_set(self.required_paths)
        if paths != sorted(paths) or TOOL_MANIFEST_NAME in paths:
            raise ValueError("Tool manifest members must be ordered and exclude the manifest itself")
        if self.required_paths != sorted(set(self.required_paths)):
            raise ValueError("Required tool material paths must be unique and ordered")
        body = self.model_dump(mode="json", exclude={"manifest_hash"})
        if canonical_json_hash(body) != self.manifest_hash:
            raise ValueError("Tool manifest hash mismatch")
        return self


class MaterialExecutionRef(ContractModel):
    """An immutable owned material address, not registration or execution authority."""

    candidate_id: str = Field(pattern=r"^tool_[0-9a-f]{64}$")
    manifest_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    binding_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    kind: Literal["script", "skill", "mcp"]
    ref_id: str = Field(min_length=1, max_length=256)
    version: str = Field(min_length=1, max_length=128)
    material_path: str
    entrypoint: str | None = Field(default=None, pattern=r"^[A-Za-z_][A-Za-z0-9_]*$", max_length=128)

    @field_validator("material_path")
    @classmethod
    def check_path(cls, value: str) -> str:
        value = material_path(value)
        if not value.startswith("materials/"):
            raise ValueError("Material execution can address only the declared owned tree")
        return value

    @model_validator(mode="after")
    def check_identity(self) -> "MaterialExecutionRef":
        if self.candidate_id != f"tool_{self.manifest_hash}":
            raise ValueError("Material identity must equal its immutable manifest")
        if (self.kind == "script") != (self.entrypoint is not None):
            raise ValueError("Only SCRIPT material declares a callable entrypoint")
        return self


@dataclass(frozen=True, slots=True)
class ToolBindingIssue:
    reason_code: str
    ref_id: str
    message: str

    def public(self) -> dict[str, str]:
        return {"reason_code": self.reason_code, "ref_id": self.ref_id, "message": self.message}


@dataclass(frozen=True, slots=True)
class OwnerEffectProfile:
    side_effect: CapabilitySideEffect
    canonical_action_ref: str | None = None
    access_profile: CapabilityAccessProfile = CapabilityAccessProfile.ORDINARY
    failure_policy: CapabilityFailurePolicy = CapabilityFailurePolicy.STOP
    timeout_seconds: float | None = None
    allowed_control_modes: tuple[ControlMode, ...] = (ControlMode.WORKSPACE, ControlMode.PROJECT)


@dataclass(frozen=True, slots=True)
class OwnerBindingResolution:
    references_resolved: bool
    owner_available: bool
    execution_admissible: bool
    issues: tuple[ToolBindingIssue, ...] = ()
    effect_profile: OwnerEffectProfile | None = None
    handler: CapabilityHandler | None = None

    def __post_init__(self) -> None:
        if self.execution_admissible and (
            not self.references_resolved or not self.owner_available
            or self.effect_profile is None or self.handler is None or self.issues
        ):
            raise ValueError("Executable binding resolution requires a real owner, effects and no unresolved issues")


class ToolBindingResolver(Protocol):
    def resolve(
        self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        materials: Mapping[str, bytes], context: ToolExecutionContext | None,
    ) -> OwnerBindingResolution: ...
