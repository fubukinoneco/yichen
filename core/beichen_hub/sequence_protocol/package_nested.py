"""Bounded assembly of explicit passive mappings from the original owner."""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Callable

from ..contracts import AbilityProtocol, sequence_canonical_hash
from .package_archive import MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES, material_path
from .package_manifest import PackageReference, PackageRequirement
from .package_materials import public_definition_bytes
from .package_protocols import PackageProtocolDeclaration, definition_key
from .package_owned_materials import OwnedMaterialMapping


@dataclass
class OwnedProtocolMaterial:
    protocol: AbilityProtocol
    files: dict[str, bytes]
    references: list[PackageReference] = field(default_factory=list)
    required_paths: list[str] = field(default_factory=list)
    requirements: list[PackageRequirement] = field(default_factory=list)
    nested_protocols: list[PackageProtocolDeclaration] = field(default_factory=list)
    owned_materials: list[OwnedMaterialMapping] = field(default_factory=list)


def merge_references(references: list[PackageReference]) -> list[PackageReference]:
    merged = {}
    for item in references:
        key = (item.kind, item.ref_id)
        previous = merged.get(key)
        if previous is None:
            merged[key] = item
            continue
        requirements = {sequence_canonical_hash(value.model_dump(mode="json")): value
                        for value in [*previous.requirements, *item.requirements]}
        merged[key] = PackageReference(kind=item.kind, ref_id=item.ref_id,
            paths=sorted(set(previous.paths) | set(item.paths)), requirements=list(requirements.values()))
    return [merged[key] for key in sorted(merged)]


def resolve_owned_definitions(protocol: AbilityProtocol, materials: dict[str, bytes], declarations: list[PackageProtocolDeclaration],
                              loader: Callable[[str], OwnedProtocolMaterial | None], *,
                              owned_materials: list[OwnedMaterialMapping] | None = None,
                              exact_loader: Callable[[PackageProtocolDeclaration], OwnedProtocolMaterial | None] | None = None) -> tuple[list[PackageProtocolDeclaration], list[PackageReference], list[str], list[PackageRequirement]]:
    pending = list(declarations)
    resolved = []
    owned = {}
    definitions = {definition_key(protocol): "protocol.json"}
    references = []
    required = []
    requirements = []
    total = sum(len(value) for value in materials.values())
    index = 0
    while index < len(pending):
        if len(pending) > MAX_PACKAGE_FILES:
            raise ValueError("Subdefinition mappings exceed the original entry budget")
        declaration = pending[index]
        index += 1
        if declaration.definition_path is not None:
            resolved.append(declaration)
            continue
        identifier = declaration.child_protocol_id
        identity = (identifier, declaration.child_version, declaration.child_definition_hash)
        if identity not in owned:
            owned[identity] = exact_loader(declaration) if exact_loader is not None else loader(identifier)
        child = owned[identity]
        if child is None:
            required.append(f"materials/protocol/{sequence_canonical_hash(identifier)}/UNRESOLVED_DEFINITION")
            resolved.append(declaration)
            continue
        key = definition_key(child.protocol)
        destination = definitions.get(key)
        if destination is None:
            prefix = f"materials/protocol/{key[2]}"
            destination = f"{prefix}/protocol.json"
            definitions[key] = destination
            carried = dict(child.files)
            carried.setdefault("protocol.json", public_definition_bytes(child.protocol.model_dump(mode="json")))
            root_moves = {item.material_root: f"materials/owned/{item.manifest_hash}"
                          for item in child.owned_materials} if owned_materials is not None else {}

            def relocated(path: str) -> str:
                for source, target in root_moves.items():
                    if path.startswith(source + "/"):
                        return target + path[len(source):]
                return f"{prefix}/{path}"

            for name, content in carried.items():
                target = material_path(relocated(name))
                if target in materials and materials[target] != content:
                    raise ValueError("Declared and original owned subdefinition material conflict")
                if target not in materials:
                    materials[target] = content
                    total += len(content)
                if len(materials) >= MAX_PACKAGE_FILES or total > MAX_PACKAGE_BYTES:
                    raise ValueError("Owned subdefinition closure exceeds the original package budget")
            for reference in child.references:
                references.append(reference.model_copy(update={"paths": [relocated(path) for path in reference.paths]}))
            required.extend(relocated(path) for path in child.required_paths)
            requirements.extend(child.requirements)
            if owned_materials is not None:
                owned_materials.extend(item.model_copy(update={
                    "parent_definition_path": f"{prefix}/{item.parent_definition_path}",
                    "material_root": root_moves[item.material_root],
                }) for item in child.owned_materials)
            pending.extend(item.model_copy(update={
                "parent_definition_path": f"{prefix}/{item.parent_definition_path}",
                "definition_path": None if item.definition_path is None else f"{prefix}/{item.definition_path}",
            }) for item in child.nested_protocols)
        resolved.append(declaration.model_copy(update={"definition_path": destination}))
    return resolved, references, sorted(set(required)), requirements
