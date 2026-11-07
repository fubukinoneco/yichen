"""Explicit passive subdefinitions, independent of PROTOCOL execution ports."""
from __future__ import annotations

from typing import Literal

from pydantic import Field, field_validator

from ..contracts import AbilityProtocol, ProtocolNodeType, sequence_canonical_hash
from ..contracts.common import ContractModel
from .package_archive import MAX_PACKAGE_FILES, material_path


def definition_path(value: str) -> str:
    path = material_path(value)
    if path != "protocol.json" and not path.startswith("materials/"):
        raise ValueError("Subdefinitions belong to carried materials, not runtime owner paths")
    return path


class PackageProtocolDeclaration(ContractModel):
    parent_definition_path: str = "protocol.json"
    node_id: str = Field(min_length=1, max_length=128)
    child_protocol_id: str = Field(min_length=1, max_length=256)
    child_version: str | None = Field(default=None, min_length=1, max_length=128)
    child_definition_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    definition_path: str | None = None

    @field_validator("parent_definition_path", "definition_path")
    @classmethod
    def check_path(cls, value: str | None) -> str | None:
        return None if value is None else definition_path(value)


class PackageProtocolMapping(ContractModel):
    parent_definition_path: str
    parent_protocol_id: str
    parent_version: str
    parent_definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    node_id: str
    child_protocol_id: str
    child_version: str
    child_definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    definition_path: str
    material_state: Literal["inert"] = "inert"

    @field_validator("parent_definition_path", "definition_path")
    @classmethod
    def check_path(cls, value: str) -> str:
        return definition_path(value)


def definition_key(protocol: AbilityProtocol) -> tuple[str, str, str]:
    return protocol.protocol_id, protocol.version, sequence_canonical_hash(protocol.model_dump(mode="json"))


def read_definition(protocol: AbilityProtocol, files: dict[str, bytes], path: str) -> AbilityProtocol | None:
    if path == "protocol.json":
        return protocol
    content = files.get(definition_path(path))
    return None if content is None else AbilityProtocol.model_validate_json(content)


def build_mappings(protocol: AbilityProtocol, files: dict[str, bytes], declarations: list[PackageProtocolDeclaration]) -> list[PackageProtocolMapping]:
    mappings = []
    seen = set()
    for declaration in declarations:
        parent = read_definition(protocol, files, declaration.parent_definition_path)
        node = None if parent is None else next((item for item in parent.nodes if item.node_id == declaration.node_id), None)
        if node is None or node.node_type != ProtocolNodeType.PROTOCOL:
            raise ValueError("A passive subdefinition mapping requires its actual parent PROTOCOL node")
        key = (declaration.parent_definition_path, declaration.node_id)
        if key in seen:
            raise ValueError("Subdefinition node mappings must be unique")
        seen.add(key)
        if declaration.definition_path is None:
            continue  # An unavailable owned definition remains an explicit gap.
        child = read_definition(protocol, files, declaration.definition_path)
        if child is None:
            continue
        if child.protocol_id != declaration.child_protocol_id:
            raise ValueError("The carried subdefinition does not match its declared protocol identity")
        if ((declaration.child_version is not None and child.version != declaration.child_version)
                or (declaration.child_definition_hash is not None and definition_key(child)[2] != declaration.child_definition_hash)):
            raise ValueError("The carried subdefinition differs from the declared exact content pin")
        mappings.append(PackageProtocolMapping(
            parent_definition_path=declaration.parent_definition_path, parent_protocol_id=parent.protocol_id,
            parent_version=parent.version, parent_definition_hash=definition_key(parent)[2], node_id=node.node_id,
            child_protocol_id=child.protocol_id, child_version=child.version, child_definition_hash=definition_key(child)[2],
            definition_path=declaration.definition_path))
    return sorted(mappings, key=lambda item: (item.parent_definition_path, item.node_id))


def definition_closure(protocol: AbilityProtocol, files: dict[str, bytes], mappings: list[PackageProtocolMapping]) -> tuple[list[AbilityProtocol], set[str]]:
    indexed = {(item.parent_definition_path, item.node_id): item for item in mappings}
    if len(indexed) != len(mappings) or list(indexed) != sorted(indexed):
        raise ValueError("Subdefinition mappings must be unique and ordered")
    pending = [("protocol.json", protocol)]
    visited: dict[tuple[str, str, str], str] = {}
    used = set()
    gaps = set()
    definitions = []
    while pending:
        path, current = pending.pop()
        key = definition_key(current)
        if key in visited:
            if visited[key] != path:
                raise ValueError("Shared immutable subdefinitions must use one carried definition path")
            continue  # Finite cycles are material, not an instruction to run.
        visited[key] = path
        if len(visited) > MAX_PACKAGE_FILES:
            raise ValueError("Subdefinition closure exceeds the original entry budget")
        definitions.append(current)
        for node in current.nodes:
            if node.node_type != ProtocolNodeType.PROTOCOL:
                continue
            mapping = indexed.get((path, node.node_id))
            if mapping is None:
                gaps.add(f"protocol-node:{current.protocol_id}:{node.node_id}")
                continue
            used.add((path, node.node_id))
            if (mapping.parent_protocol_id, mapping.parent_version, mapping.parent_definition_hash) != key:
                raise ValueError("Subdefinition parent pin mismatch")
            child = read_definition(protocol, files, mapping.definition_path)
            if child is None:
                gaps.add(mapping.definition_path)
                continue
            if (mapping.child_protocol_id, mapping.child_version, mapping.child_definition_hash) != definition_key(child):
                raise ValueError("Subdefinition child pin mismatch")
            pending.append((mapping.definition_path, child))
    if set(indexed) - used:
        raise ValueError("Subdefinition mappings contain unreachable parent nodes")
    return definitions, gaps
