"""Passive per-node snapshots of complete immutable owned tool material trees."""
from __future__ import annotations

from pydantic import Field, field_validator

from ..contracts import AbilityProtocol, ProtocolNodeType
from ..contracts.common import ContractModel
from .package_archive import material_path
from .package_protocols import definition_path, read_definition


class OwnedMaterialMapping(ContractModel):
    parent_definition_path: str = "protocol.json"
    node_id: str = Field(min_length=1, max_length=128)
    candidate_id: str = Field(pattern=r"^tool_[0-9a-f]{64}$")
    manifest_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    binding_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    material_root: str
    accepted_tool_definition_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")

    @field_validator("parent_definition_path")
    @classmethod
    def check_definition(cls, value: str) -> str:
        return definition_path(value)

    @field_validator("material_root")
    @classmethod
    def check_root(cls, value: str) -> str:
        value = material_path(value)
        if not value.startswith("materials/"):
            raise ValueError("Owned snapshots belong to the passive carried material tree")
        return value


def verify_owned_materials(protocol: AbilityProtocol, files: dict[str, bytes],
                           mappings: list[OwnedMaterialMapping], definition_paths: set[str]) -> set[str]:
    from ..capabilities.tool_package_contracts import ToolBinding
    from ..capabilities.tool_package_author import ToolPackageAuthor
    from ..capabilities.tool_package_storage import _verify_files
    from .material_execution import material_execution_ref

    indexed = {(item.parent_definition_path, item.node_id): item for item in mappings}
    if len(indexed) != len(mappings) or list(indexed) != sorted(indexed):
        raise ValueError("Owned material node mappings must be unique and ordered")
    roots: dict[str, str] = {}
    gaps: set[str] = set()
    for (parent_path, node_id), mapping in indexed.items():
        if parent_path not in definition_paths:
            raise ValueError("Owned snapshots cannot bind unreachable protocol definitions")
        parent = read_definition(protocol, files, parent_path)
        node = next((item for item in parent.nodes if item.node_id == node_id), None) if parent else None
        if node is None or node.node_type not in {ProtocolNodeType.TOOL, ProtocolNodeType.SCRIPT, ProtocolNodeType.SKILL, ProtocolNodeType.MCP}:
            raise ValueError("Owned snapshot requires its actual execution node")
        prefix = mapping.material_root + "/"
        carried = {name[len(prefix):]: data for name, data in files.items() if name.startswith(prefix)}
        if not carried:
            gaps.add(f"{prefix}tool_manifest.json")
            continue
        definition, manifest = _verify_files(carried)
        if (mapping.manifest_hash != manifest.manifest_hash or mapping.candidate_id != f"tool_{manifest.manifest_hash}"
                or mapping.binding_hash != ToolPackageAuthor.binding_hash(definition, manifest)):
            raise ValueError("Owned snapshot differs from its exact complete tool manifest")
        previous = roots.setdefault(manifest.manifest_hash, mapping.material_root)
        if previous != mapping.material_root:
            raise ValueError("Shared immutable owned trees must use one carried material root")
        if node.node_type == ProtocolNodeType.TOOL:
            if (node.interface_ref is None or node.interface_ref.ref_id != definition.package_id
                    or mapping.accepted_tool_definition_hash is None):
                raise ValueError("An ordinary authored tool snapshot must retain its original tool identity and pin")
            binding = node.metadata.get("owner_binding")
            if binding is not None and binding.get("definition_hash") != mapping.accepted_tool_definition_hash:
                raise ValueError("The snapshot differs from the node's accepted ordinary tool definition")
        else:
            binding = ToolBinding.model_validate(node.metadata["owner_binding"])
            if binding != definition.binding or node.metadata.get("owner_binding_hash") not in {None, mapping.binding_hash}:
                raise ValueError("The node and captured owned material binding do not agree")
            ref = node.metadata.get("material_execution_ref")
            if ref is not None and material_execution_ref(definition, manifest).model_dump(mode="json") != ref:
                raise ValueError("The captured tree differs from the node's on-demand material address")
        gaps.update(f"{prefix}{name}" for name in manifest.missing_materials)
    for parent_path in definition_paths:
        parent = read_definition(protocol, files, parent_path)
        for node in parent.nodes if parent else []:
            if (node.node_type in {ProtocolNodeType.SCRIPT, ProtocolNodeType.SKILL, ProtocolNodeType.MCP}
                    and node.metadata.get("owner_binding") is not None and (parent_path, node.node_id) not in indexed):
                gaps.add(f"owned-material-node:{parent_path}:{node.node_id}")
    return gaps
