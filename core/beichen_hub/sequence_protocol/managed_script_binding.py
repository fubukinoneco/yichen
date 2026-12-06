"""Immutable material pin shared by tool and SCRIPT adapters; no registration authority."""
from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from ..capabilities.tool_package_contracts import (
    ToolPackageDefinition, ToolPackageManifest, validate_object_schema,
)
from .managed_script_worker import RUNTIME_PROFILE, declared_source_layout, script_execution_pin


@dataclass(frozen=True, slots=True)
class ManagedScriptMaterial:
    ref_id: str
    version: str
    source: bytes
    source_sha256: str
    sources: tuple[tuple[str, bytes], ...]
    material_path: str
    entrypoint: str
    definition_hash: str
    source_tree_sha256: str
    manifest_hash: str
    input_schema_json: str
    output_schema_json: str
    imports: tuple[str, ...]

    @classmethod
    def from_package(
        cls, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        materials: Mapping[str, bytes],
    ) -> "ManagedScriptMaterial":
        binding = definition.binding
        if (binding.runtime_profile != RUNTIME_PROFILE or binding.entrypoint is None
                or binding.version is None or binding.material_path is None):
            raise ValueError("Managed SCRIPT profile or material is invalid")
        sources: dict[str, bytes] = {}
        for member in manifest.members:
            if not member.path.startswith("materials/") or not member.path.endswith(".py"):
                continue
            data = materials[member.path]
            if (not isinstance(data, bytes) or member.size_bytes != len(data)
                    or member.sha256 != hashlib.sha256(data).hexdigest()):
                raise ValueError(f"Managed SCRIPT source differs from its immutable manifest: {member.path}")
            sources[member.path] = data
        _, imports = declared_source_layout(sources, binding.material_path, binding.entrypoint)
        pin = script_execution_pin(sources, binding.material_path, binding.entrypoint)
        if binding.definition_hash is not None and binding.definition_hash != pin["definition_hash"]:
            raise ValueError("Managed SCRIPT exact callable/source-tree pin differs from its material")
        source = sources[binding.material_path]
        source_hash = hashlib.sha256(source).hexdigest()
        for schema in (definition.input_schema, definition.output_schema):
            validate_object_schema(schema)
        return cls(
            ref_id=binding.ref_id, version=binding.version, source=source,
            sources=tuple(sorted(sources.items())), material_path=binding.material_path,
            entrypoint=binding.entrypoint, definition_hash=pin["definition_hash"],
            source_tree_sha256=pin["source_tree_sha256"],
            source_sha256=source_hash, manifest_hash=manifest.manifest_hash,
            input_schema_json=json.dumps(definition.input_schema, ensure_ascii=False, allow_nan=False),
            output_schema_json=json.dumps(definition.output_schema, ensure_ascii=False, allow_nan=False),
            imports=imports,
        )

    def pin(self) -> dict[str, Any]:
        return {
            "kind": "script", "ref_id": self.ref_id, "version": self.version,
            "runtime_profile": RUNTIME_PROFILE, "entrypoint": self.entrypoint, "material_path": self.material_path,
            "source_sha256": self.source_sha256, "manifest_hash": self.manifest_hash,
            **script_execution_pin(dict(self.sources), self.material_path, self.entrypoint),
        }
