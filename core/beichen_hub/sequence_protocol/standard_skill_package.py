"""Bridge the Agent Skills directory format to the existing immutable package owner."""
from __future__ import annotations

from collections.abc import Mapping

from core.shared.project_bound_skill_wire import bound_skill_package

from ..capabilities.tool_package_contracts import ToolBindingKind, ToolPackageDefinition
from ..contracts import canonical_json_hash
from .managed_async_contract import async_input_schema, async_output_schema
from .package_archive import hash_bytes
from .standard_skill import StandardSkill, read_standard_skill


_PACKAGE_PREFIX = "user.tools.imported_agent_skill"
_LLM_PREFIX = "user_tool_agent_skill_"
_MATERIAL_PREFIX = "materials/agent_skill/"


def uses_standard_skill_namespace(package_id: str) -> bool:
    return package_id == _PACKAGE_PREFIX or package_id.startswith(_PACKAGE_PREFIX + ".")


def _package_id(name: str) -> str:
    return _PACKAGE_PREFIX + ".s_" + name.replace("-", "_")


def _material_path(name: str) -> str:
    return f"{_MATERIAL_PREFIX}{name}/SKILL.md"


def _llm_name(name: str) -> str:
    return _LLM_PREFIX + hash_bytes(name.encode("ascii"))[:40]


def owned_skill_tree(material_path: str, files: Mapping[str, bytes]) -> dict[str, bytes]:
    prefix = material_path.removesuffix("SKILL.md")
    return {path: data for path, data in files.items() if path.startswith(prefix)}


def owned_skill_digest(files: Mapping[str, bytes]) -> str:
    return canonical_json_hash({path: hash_bytes(data) for path, data in sorted(files.items())})


def from_standard_skill_archive(files: Mapping[str, bytes], *, project_package_id: str | None = None
                                ) -> tuple[ToolPackageDefinition, dict[str, bytes]]:
    roots = {path.partition("/")[0] for path in files}
    if len(roots) != 1 or any("/" not in path for path in files):
        raise ValueError("Expected one complete Agent Skills directory inside the ZIP")
    name = roots.pop()
    tree = {path.split("/", 1)[1]: data for path, data in files.items()}
    skill = read_standard_skill(tree, directory_name=name)
    owned = {f"{_MATERIAL_PREFIX}{name}/{path}": data for path, data in tree.items()}
    if project_package_id is not None and bound_skill_package(project_package_id) is None:
        raise ValueError("Invalid private project Skill identity")
    return _definition(skill, owned, project_package_id=project_package_id), owned


def _definition(skill: StandardSkill, owned: Mapping[str, bytes], *,
                project_package_id: str | None = None, legacy_label: bool = False) -> ToolPackageDefinition:
    name = skill.metadata["name"]
    label = skill.metadata.get("metadata", {}).get("yichen-display-name", "").strip()
    if legacy_label or project_package_id or not label or len(label) > 128 or not label.isprintable():
        label = name
    package_id = project_package_id or _package_id(name)
    # The publisher's optional version label is not an immutable byte identity.
    input_schema = {"type": "object", "properties": {"request": {"type": "string", "minLength": 1,
                    "maxLength": 8192}}, "required": ["request"], "additionalProperties": False}
    output_schema = {"type": "object", "properties": {"result": {"type": "string"}},
                     "required": ["result"], "additionalProperties": False}
    return ToolPackageDefinition.model_validate({
        "package_id": package_id, "version": skill.tree_hash, "llm_name": _llm_name(project_package_id or name),
        "display_name": label, "description": skill.metadata["description"],
        "input_schema": async_input_schema(input_schema), "output_schema": async_output_schema(output_schema),
        "binding": {"kind": "skill", "ref_id": package_id, "version": skill.tree_hash,
                    "definition_hash": owned_skill_digest(owned), "material_path": _material_path(name)},
    })


def read_owned_standard_skill(definition: ToolPackageDefinition, files: Mapping[str, bytes]) -> StandardSkill | None:
    if not uses_standard_skill_namespace(definition.package_id):
        return None
    binding = definition.binding
    if (binding.kind != ToolBindingKind.SKILL or binding.material_path is None
            or not binding.material_path.startswith(_MATERIAL_PREFIX)
            or not binding.material_path.endswith("/SKILL.md")):
        raise ValueError("The imported Skill namespace requires an owned Skill directory")
    name = binding.material_path.removeprefix(_MATERIAL_PREFIX).removesuffix("/SKILL.md")
    prefix = f"{_MATERIAL_PREFIX}{name}/"
    owned = owned_skill_tree(binding.material_path, files)
    skill = read_standard_skill({path.removeprefix(prefix): data for path, data in owned.items()}, directory_name=name)
    alias = definition.package_id if bound_skill_package(definition.package_id) is not None else None
    # Older imports used the directory slug even when the file included a label.
    if (definition != _definition(skill, owned, project_package_id=alias, legacy_label=definition.display_name == name)
            or any(path.startswith("materials/") and not path.startswith(prefix) for path in files)):
        raise ValueError("The imported Skill identity does not match its exact owned tree")
    return skill


def export_standard_skill_files(skill: StandardSkill) -> dict[str, bytes]:
    name = skill.metadata["name"]
    return {f"{name}/{item.path}": skill.resource(item.path) for item in skill.manifest}
