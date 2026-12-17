"""On-demand owned material uses the installed owners, without mature promotion."""
from __future__ import annotations

from collections.abc import Mapping
from copy import deepcopy
from dataclasses import replace
from typing import Any

from jsonschema import Draft202012Validator, ValidationError

from core.shared.project_bound_skill_wire import bound_skill_package

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..capabilities.packages import BEICHEN_PACKAGE_ID
from ..capabilities.tool_package_contracts import (
    MaterialExecutionRef, OwnerBindingResolution, OwnerEffectProfile, ToolBindingIssue,
    ToolBindingKind, ToolPackageDefinition, ToolPackageManifest,
)
from ..capabilities.tool_package_storage import load_tool_candidate
from ..contracts import CapabilityAccessProfile, CapabilityDefinition, CapabilitySideEffect
from ..errors import HubRuntimeError


MATERIAL_BLOCKED = "beichen.sequence_material_binding_blocked"


def material_execution_ref(definition: ToolPackageDefinition, manifest: ToolPackageManifest) -> MaterialExecutionRef:
    from ..capabilities.tool_package_author import ToolPackageAuthor

    binding = definition.binding
    if bound_skill_package(definition.package_id):
        raise ValueError("Complete project Skills require their accepted project binding")
    path = "materials/mcp_connection.json" if binding.kind == ToolBindingKind.MCP else binding.material_path
    if binding.kind not in {ToolBindingKind.SCRIPT, ToolBindingKind.SKILL, ToolBindingKind.MCP} or path is None:
        raise ValueError("Only explicitly owned SCRIPT/SKILL/MCP trees have on-demand material addresses")
    return MaterialExecutionRef(candidate_id=f"tool_{manifest.manifest_hash}", manifest_hash=manifest.manifest_hash,
        binding_hash=ToolPackageAuthor.binding_hash(definition, manifest), kind=binding.kind.value,
        ref_id=binding.ref_id, version=str(binding.version), material_path=path, entrypoint=binding.entrypoint)


def read_material(author: Any, ref: MaterialExecutionRef | Mapping[str, Any]) -> tuple[ToolPackageDefinition, ToolPackageManifest, dict[str, bytes]]:
    ref = MaterialExecutionRef.model_validate(ref)
    definition, manifest, files = load_tool_candidate(author.store, ref.candidate_id)
    if material_execution_ref(definition, manifest) != ref:
        raise ValueError("The material address differs from its exact original manifest, path or entry")
    if not manifest.content_complete or definition.binding.definition_hash is None:
        raise ValueError("Use a complete explicitly prepared immutable material candidate")
    return definition, manifest, files


class MaterialExecutionBindingHandler:
    """A trusted exact-tree proxy; it never substitutes an accepted tool head."""

    def __init__(self, author: Any, ref: MaterialExecutionRef, profile: OwnerEffectProfile) -> None:
        self.author, self.ref, self.profile = author, ref, profile

    def _resolve_owner(self, context: ToolExecutionContext | None) -> tuple[ToolPackageDefinition, OwnerBindingResolution]:
        definition, manifest, files = read_material(self.author, self.ref)
        resolution = self.author.binding_resolver.resolve(definition=definition, manifest=manifest,
            materials=files, context=context)
        if (not resolution.execution_admissible or resolution.handler is None
                or resolution.effect_profile != self.profile):
            raise HubRuntimeError(MATERIAL_BLOCKED, "The exact material owner, dependency or effect profile is unavailable.",
                details={"issues": [item.public() for item in resolution.issues]})
        if definition.binding.kind == ToolBindingKind.SKILL:
            from .managed_skill_owner import _ManagedSkillHandler
            if not isinstance(resolution.handler, _ManagedSkillHandler):
                raise HubRuntimeError(MATERIAL_BLOCKED, "The installed Skill owner has no typed material handler.")
            resolution = replace(resolution, handler=replace(resolution.handler, material_ref=self.ref))
        return definition, resolution

    def assert_current_binding(self, context: ToolExecutionContext) -> None:
        self._resolve_owner(context)

    def unwrap_owner_handler(self, owner: Any, context: ToolExecutionContext) -> Any:
        _, resolution = self._resolve_owner(context)
        if getattr(resolution.handler, "owner", None) is not owner:
            raise HubRuntimeError(MATERIAL_BLOCKED, "The material belongs to a different typed execution owner.")
        return resolution.handler

    def node_contract(self, context: ToolExecutionContext | None = None) -> tuple[dict[str, Any], dict[str, Any] | None]:
        definition, resolution = self._resolve_owner(context)
        reader = getattr(resolution.handler, "node_contract", None)
        contracts = reader() if callable(reader) else (definition.input_schema, definition.output_schema)
        return deepcopy(contracts[0]), deepcopy(contracts[1])

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        _, resolution = self._resolve_owner(context)
        return resolution.handler.execute(arguments, context)


class PendingMcpMaterialBindingHandler:
    """Declared contract only; real SDK admission belongs to the first dispatch."""

    def __init__(self, author: Any, ref: MaterialExecutionRef, owner: Any, profile: OwnerEffectProfile) -> None:
        self.author, self.ref, self.owner, self.profile = author, ref, owner, profile

    def node_contract(self, context: ToolExecutionContext | None = None) -> tuple[dict[str, Any], dict[str, Any]]:
        del context
        definition, _, _ = read_material(self.author, self.ref)
        return deepcopy(definition.input_schema), deepcopy(definition.output_schema)

    def admit(self, arguments: dict[str, Any], context: ToolExecutionContext, *, operation_id: str,
              admission: Any, extra_authorizer: Any) -> OwnerBindingResolution:
        definition, manifest, files = read_material(self.author, self.ref)
        Draft202012Validator(definition.input_schema).validate(arguments)
        owner = getattr(self.author.binding_resolver, "mcp_owner", None)
        if owner is not self.owner:
            raise HubRuntimeError(MATERIAL_BLOCKED, "The original MCP material owner changed before admission.")
        result = owner.admit_candidate(definition=definition, manifest=manifest, materials=files,
            context=context, operation_id=operation_id, admission=admission,
            extra_authorizer=extra_authorizer)
        if result.execution_admissible:
            return resolve_material_binding(self.author, self.ref, context)
        return result


def resolve_material_binding(author: Any, ref: MaterialExecutionRef | Mapping[str, Any],
                             context: ToolExecutionContext | None, *, admit: bool = False) -> OwnerBindingResolution:
    ref = MaterialExecutionRef.model_validate(ref)
    try:
        definition, manifest, files = read_material(author, ref)
    except (ValueError, OSError, KeyError):
        return OwnerBindingResolution(False, False, False, issues=(ToolBindingIssue(
            "material_execution_pin_invalid", ref.ref_id, "The exact complete prepared material address cannot be verified."),))
    if admit and definition.binding.kind == ToolBindingKind.MCP:
        from .managed_mcp_owner import ManagedMcpOwner
        owner = getattr(author.binding_resolver, "mcp_owner", None)
        if isinstance(owner, ManagedMcpOwner) and context is not None:
            resolution = owner.admit_candidate(definition=definition, manifest=manifest, materials=files, context=context)
        else:
            resolution = author.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
    else:
        resolution = author.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
    if (not admit and definition.binding.kind == ToolBindingKind.MCP and not resolution.execution_admissible
            and {item.reason_code for item in resolution.issues} == {"mcp_connection_binding_unresolved"}):
        from .managed_mcp_admission import candidate_target
        from .managed_mcp_owner import ManagedMcpOwner

        owner = getattr(author.binding_resolver, "mcp_owner", None)
        if isinstance(owner, ManagedMcpOwner):
            target = candidate_target(owner, definition, files)
            declared = owner._resolve_target(target, definition, manifest, admitted=False)
            if (declared.effect_profile is not None
                    and {item.reason_code for item in declared.issues} == {"mcp_connection_admission_required"}):
                return replace(declared, handler=PendingMcpMaterialBindingHandler(author, ref, owner, declared.effect_profile))
            return declared
    if not resolution.execution_admissible or resolution.effect_profile is None:
        return resolution
    return replace(resolution, handler=MaterialExecutionBindingHandler(author, ref, resolution.effect_profile))


def resolve_node_binding(author: Any, node: Any, context: ToolExecutionContext) -> OwnerBindingResolution:
    from ..capabilities.tool_package_contracts import ToolBinding

    binding = ToolBinding.model_validate(node.metadata["owner_binding"])
    ref = node.metadata.get("material_execution_ref")
    if ref is None:
        return author.resolve_owned_binding(binding, context, binding_hash=node.metadata.get("owner_binding_hash"))
    definition, manifest, _ = read_material(author, ref)
    if definition.binding != binding or node.metadata.get("owner_binding_hash") not in {None, author.binding_hash(definition, manifest)}:
        raise ValueError("The graph binding differs from its exact material address")
    return resolve_material_binding(author, ref, context)


def node_contract(author: Any, node: Any, context: ToolExecutionContext) -> tuple[dict[str, Any], dict[str, Any] | None]:
    resolution = resolve_node_binding(author, node, context)
    if isinstance(resolution.handler, PendingMcpMaterialBindingHandler):
        return resolution.handler.node_contract(context)
    if not resolution.execution_admissible or resolution.handler is None:
        raise ValueError("The exact original typed material contract is unavailable")
    return resolution.handler.node_contract(context)


class SequenceMaterialUseHandler:
    def __init__(self, author: Any, authorizer: Any) -> None:
        self.author, self.authorizer = author, authorizer

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
            raise HubRuntimeError(MATERIAL_BLOCKED, "Material use requires the original executor-owned operation.")
        ref = MaterialExecutionRef.model_validate(arguments["material_ref"])
        definition, _, _ = read_material(self.author, ref)
        value = arguments["arguments"]
        try:
            Draft202012Validator(definition.input_schema).validate(value)
        except ValidationError as exc:
            raise HubRuntimeError(MATERIAL_BLOCKED, "The material input does not match its declared owner contract.") from exc
        # The public entry is not a blanket grant; process effects recheck the same
        # Beichen caller policy before discovery and again at the owner's boundary.
        if ref.kind in {"script", "mcp"}:
            reason = self.authorizer(context, "process.control")
            if reason is not None:
                raise HubRuntimeError(MATERIAL_BLOCKED, "Current Beichen authority denied material execution.",
                    details={"reason_code": reason})
        resolution = resolve_material_binding(self.author, ref, context, admit=True)
        if not resolution.execution_admissible or resolution.handler is None:
            raise HubRuntimeError(MATERIAL_BLOCKED, "The installed material owner did not admit this exact binding.",
                details={"issues": [item.public() for item in resolution.issues]})
        return resolution.handler.execute(value, context)


class SequenceMaterialCapabilityProvider:
    provider_id = "sequence_owned_material_use"

    def __init__(self, author: Any, authorizer: Any) -> None:
        self.author, self.authorizer = author, authorizer

    def load(self) -> tuple[CapabilityRegistration, ...]:
        schema = MaterialExecutionRef.model_json_schema()
        return (CapabilityRegistration(definition=CapabilityDefinition(
            capability_id="beichen.sequence.use_material", llm_name="beichen_sequence_use_material",
            description="按 prepare 返回的精确 material_ref 按需调用 owned SCRIPT/SKILL/MCP，不要求晋升普通工具。候选和导入不授执行权；原 owner 复核完整材料、schema、依赖及当前北辰治理。MCP 显式 use 可初始化列举精确 stdio 连接，随后至多调用一次；Skill 复用原 input/resume_invocation_id 和受管 continuation。不安装依赖，不接受任意 shell、路径或 latest。",
            input_schema={"type": "object", "properties": {"material_ref": schema, "arguments": {"type": "object"}},
                "required": ["material_ref", "arguments"], "additionalProperties": False},
            output_schema={"type": "object"}, strict=False, package_id=BEICHEN_PACKAGE_ID,
            side_effect=CapabilitySideEffect.EXTERNAL, access_profile=CapabilityAccessProfile.EFFECTFUL,
            timeout_seconds=380.0), handler=SequenceMaterialUseHandler(self.author, self.authorizer)),)
