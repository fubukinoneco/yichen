"""Passive Agent Skills material from an already-owned, skill-relative tree."""
from __future__ import annotations

import codecs
import json
from collections.abc import Mapping
from dataclasses import asdict, dataclass, field
from types import MappingProxyType
from typing import Any

from core.shared.agent_skill_material import (
    MAX_ANCHOR_BYTES,
    bounded_json_value as _json_value,
    read_skill_text,
    unique_pairs as _unique_pairs,
)

from ..errors import HubRuntimeError

from ..contracts.sequence_protocol import (
    AbilityProtocol,
    ProtocolNodeType,
    sequence_canonical_hash,
)
from .package_archive import (
    MAX_FILE_BYTES,
    MAX_PACKAGE_BYTES,
    MAX_PACKAGE_FILES,
    hash_bytes,
    material_path,
    validate_member_set,
)

_NODE_TYPES = {kind.value for kind in ProtocolNodeType}


def _skill_path(value: str) -> str:
    try:
        return material_path(value)
    except HubRuntimeError:
        raise ValueError("Invalid skill material path") from None


def _binary_hint(content: bytes) -> bool:
    """Sniff only a prefix; resource contents are never bulk-decoded."""
    sample = content[:4096]
    if any(byte < 32 and byte not in (9, 10, 13) for byte in sample):
        return True
    try:
        codecs.getincrementaldecoder("utf-8")().decode(
            sample, final=len(content) <= len(sample),
        )
    except UnicodeDecodeError:
        return True
    return False


@dataclass(frozen=True)
class SkillFile:
    path: str
    size: int
    sha256: str
    binary: bool


@dataclass(frozen=True)
class StandardSkill:
    """Metadata first, body when requested, resource bytes/optional graph on demand."""
    metadata: dict[str, Any]
    body: str = field(repr=False)
    manifest: tuple[SkillFile, ...]
    tree_hash: str
    _files: Mapping[str, bytes] = field(repr=False)

    def resource(self, path: str) -> bytes:
        return self._files[_skill_path(path)]

    def graph(self) -> dict[str, Any]:
        absent = {"status": "absent", "display_only": True}
        reference = self.metadata.get("metadata", {}).get("yichen-flow")
        if reference is None:
            return absent
        try:
            content = self._files.get(_skill_path(reference))
            if content is None:
                return absent
            return _parse_graph(content)
        except (ValueError, TypeError, RecursionError):
            return {
                "status": "unavailable",
                "display_only": True,
                "reason": "Invalid or over-budget optional yichen-flow graph",
            }


def _parse_graph(content: bytes) -> dict[str, Any]:
    if len(content) > MAX_ANCHOR_BYTES:
        raise ValueError("Graph byte budget exceeded")
    graph = _json_value(
        json.loads(content.decode("utf-8"), object_pairs_hook=_unique_pairs),
        [MAX_ANCHOR_BYTES, 4 * MAX_ANCHOR_BYTES],
    )
    if (not isinstance(graph, dict) or type(graph.get("schema_version")) is not int
            or graph["schema_version"] != 1):
        raise ValueError("Invalid graph schema version")
    nodes, edges = graph.get("nodes"), graph.get("edges")
    if (not isinstance(nodes, list) or not isinstance(edges, list)
            or len(nodes) > 128 or len(edges) > 256):
        raise ValueError("Invalid graph collections or budget")
    identifiers: set[str] = set()
    for node in nodes:
        if not isinstance(node, dict) or any(
            not isinstance(node.get(key), str) or not node[key].strip()
            for key in ("id", "type", "title")
        ):
            raise ValueError("Invalid display node")
        if node["id"] in identifiers or node["type"] not in _NODE_TYPES:
            raise ValueError("Duplicate node ID or unregistered node type")
        identifiers.add(node["id"])
    for edge in edges:
        if not isinstance(edge, dict) or any(
            not isinstance(edge.get(key), str) or edge[key] not in identifiers
            for key in ("from", "to")
        ):
            raise ValueError("Invalid graph endpoint")
        if edge.get("label") is not None and not isinstance(edge["label"], str):
            raise ValueError("Invalid graph edge label")
    return {
        "status": "available", "display_only": True, "schema_version": 1,
        "nodes": [{key: node[key] for key in ("id", "type", "title")} for node in nodes],
        "edges": [{key: edge[key] for key in ("from", "to", "label") if edge.get(key) is not None} for edge in edges],
    }


def read_standard_skill(
    files: Mapping[str, bytes], *, directory_name: str,
) -> StandardSkill:
    """Read one owned tree. Keys are skill-relative; owner supplies its basename.

    No filesystem discovery, execution, or authorization occurs. All original
    bytes remain available by exact manifest path, including SKILL.md itself.
    """
    if len(files) > MAX_PACKAGE_FILES:
        raise ValueError("Package entry budget exceeded")
    owned = dict(files)
    for path, content in owned.items():
        _skill_path(path)
        if not isinstance(content, bytes):
            raise ValueError("Skill material must contain bytes")
        if len(content) > MAX_FILE_BYTES:
            raise ValueError("Package file byte budget exceeded")
    validate_member_set(list(owned))
    if sum(len(content) for content in owned.values()) > MAX_PACKAGE_BYTES:
        raise ValueError("Expanded package byte budget exceeded")
    metadata, body = read_skill_text(owned.get("SKILL.md"), directory_name=directory_name, max_anchor_bytes=MAX_ANCHOR_BYTES)
    manifest = tuple(
        SkillFile(path, len(content), hash_bytes(content), _binary_hint(content))
        for path, content in sorted(owned.items())
    )
    return StandardSkill(
        metadata, body, manifest,
        sequence_canonical_hash([asdict(item) for item in manifest]),
        MappingProxyType(owned),
    )


def projection_for_protocol(protocol: AbilityProtocol) -> dict[str, Any]:
    """Three passive views; original graph references must be treated read-only."""
    return {
        "description": {
            "protocol_id": protocol.protocol_id,
            "name": protocol.protocol_name,
            "version": protocol.version,
            "description": protocol.description,
        },
        # An in-memory protocol is not evidence of any owned local file.
        "files": {"status": "absent", "manifest": ()},
        "graph": {
            "status": "available", "display_only": True,
            "entry_node": protocol.entry_node,
            "nodes": protocol.nodes,
            "bindings": protocol.bindings,
        },
    }
