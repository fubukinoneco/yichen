"""Passive public material pins and explicit immutable candidate preparation."""
from __future__ import annotations

from collections.abc import Mapping
from typing import Any

from .provider import ToolExecutionContext
from .tool_package_contracts import ToolBindingKind, ToolPackageDefinition, ToolPackageManifest


def _without_material_pin(definition: ToolPackageDefinition) -> ToolPackageDefinition:
    body = definition.model_dump(mode="json")
    body["binding"]["definition_hash"] = None
    return ToolPackageDefinition.model_validate(body)


def inspect_binding_preparation(definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                                materials: Mapping[str, bytes], resolver: Any) -> dict[str, Any]:
    binding = definition.binding
    try:
        if binding.kind == ToolBindingKind.SCRIPT:
            from ..sequence_protocol.managed_script_binding import ManagedScriptMaterial
            material = ManagedScriptMaterial.from_package(_without_material_pin(definition), manifest,
                                                         materials)
            owner_pin, digest = material.pin(), material.definition_hash
        elif binding.kind == ToolBindingKind.SKILL:
            from ..sequence_protocol.managed_skill_material import ManagedSkillMaterial
            material = ManagedSkillMaterial.from_package(definition, manifest, materials)
            owner_pin, digest = material.pin(), material.definition_hash
        elif binding.kind == ToolBindingKind.MCP:
            from ..sequence_protocol.managed_mcp_material import missing_program_pins
            missing = missing_program_pins(materials)
            if missing:
                return {"state": "requires_program_pins", "kind": binding.kind.value,
                        "missing_program_pins": missing,
                        "reason_code": "mcp_explicit_program_preparation_required"}
            owner = getattr(resolver, "mcp_owner", None)
            if owner is None:
                return {"state": "blocked", "kind": binding.kind.value,
                        "reason_code": "mcp_owner_unavailable"}
            pin = owner.candidate_binding_pin(definition=definition, materials=materials)
            owner_pin, digest = pin["owner_pin"], pin["definition_hash"]
        else:
            return {"state": "exact_reference_required", "kind": binding.kind.value,
                    "binding": binding.model_dump(mode="json"),
                    "reason_code": "describe_the_exact_referenced_owner"}
        body = definition.model_dump(mode="json")
        body["binding"]["definition_hash"] = digest
        prepared = ToolPackageDefinition.model_validate(body)
        return {"state": "ready", "kind": binding.kind.value, "definition_hash": digest,
                "owner_pin": owner_pin, "binding": prepared.binding.model_dump(mode="json"),
                "prepared_definition": prepared.model_dump(mode="json"),
                "matches_declared_pin": binding.definition_hash == digest}
    except (ValueError, TypeError, KeyError, UnicodeError, SyntaxError, OSError):
        return {"state": "blocked", "kind": binding.kind.value,
                "reason_code": "owned_material_pin_unavailable"}


def prepare_binding_materials(definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                              materials: Mapping[str, bytes], resolver: Any,
                              context: ToolExecutionContext) -> tuple[ToolPackageDefinition, dict[str, bytes], dict[str, Any]]:
    owned = {path: data for path, data in materials.items() if path.startswith("materials/")}
    program_pins_read = False
    if definition.binding.kind == ToolBindingKind.MCP:
        owner = getattr(resolver, "mcp_owner", None)
        if owner is None:
            raise ValueError("MCP material preparation requires its installed original owner")
        owned, program_pins_read = owner.prepare_candidate_materials(materials=owned, context=context)
    inspected = inspect_binding_preparation(definition, manifest, owned, resolver)
    if inspected["state"] != "ready":
        raise ValueError("The declared complete material cannot yield an exact owner pin: " + inspected["reason_code"])
    prepared = ToolPackageDefinition.model_validate(inspected["prepared_definition"])
    return prepared, owned, {"owner_pin": inspected["owner_pin"],
                             "program_pins_read": program_pins_read,
                             "definition_hash": inspected["definition_hash"]}
