"""One owned Skill material calculation for passive pins and actual child admission."""
from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from ..capabilities.tool_package_contracts import ToolBindingKind, ToolPackageDefinition, ToolPackageManifest
from .managed_async_contract import business_contract
from .standard_skill_package import owned_skill_digest, owned_skill_tree, read_owned_standard_skill


@dataclass(frozen=True, slots=True)
class ManagedSkillMaterial:
    ref_id: str
    version: str
    material_path: str
    definition_hash: str
    instructions: str
    materials: dict[str, str]
    input_schema: dict[str, Any]
    output_schema: dict[str, Any]
    material_count: int

    @classmethod
    def from_package(cls, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                     materials: Mapping[str, bytes]) -> "ManagedSkillMaterial":
        binding = definition.binding
        if binding.kind != ToolBindingKind.SKILL or binding.material_path is None:
            raise ValueError("Skill requires its owned SKILL.md anchor")
        inputs, outputs = business_contract(definition.input_schema, definition.output_schema)
        tree = owned_skill_tree(binding.material_path, materials)
        tree_hash = owned_skill_digest(tree)
        if (binding.material_path not in tree or not manifest.content_complete
                or manifest.missing_materials or set(tree) - set(manifest.required_paths)):
            raise ValueError("Skill requires its complete declared exact owned tree")
        standard = read_owned_standard_skill(definition, materials)
        if standard is None:
            text = {path: data.decode("utf-8") for path, data in tree.items()}
            instructions = text.pop(binding.material_path)
        else:
            # The original immutable tree remains on disk. Only the entry body
            # is activation guidance; resources and display metadata are passive.
            instructions, text = standard.body, {}
        if not instructions.strip() or len(instructions) > 65_536 or len(text) > 64:
            raise ValueError("Skill guidance and materials exceed their bounded text profile")
        if sum(len(value.encode("utf-8")) for value in text.values()) + len(instructions.encode("utf-8")) > 131_072:
            raise ValueError("Skill material input exceeds the managed child byte allowance")
        return cls(binding.ref_id, str(binding.version), binding.material_path, tree_hash,
                   instructions, text, inputs, outputs, len(tree))

    def pin(self) -> dict[str, Any]:
        return {"kind": "skill", "ref_id": self.ref_id, "version": self.version,
                "material_path": self.material_path, "definition_hash": self.definition_hash,
                "material_count": self.material_count}
