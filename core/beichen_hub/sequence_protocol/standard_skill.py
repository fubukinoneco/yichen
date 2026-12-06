"""Passive Agent Skills material from an already-owned, skill-relative tree."""
from __future__ import annotations

import codecs
import json
import re
from collections.abc import Mapping
from dataclasses import asdict, dataclass, field
from types import MappingProxyType
from typing import Any

import yaml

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

MAX_ANCHOR_BYTES = 64 * 1024
_STANDARD_FIELDS = {
    "name", "description", "license", "compatibility", "metadata", "allowed-tools",
}
_NODE_TYPES = {kind.value for kind in ProtocolNodeType}


def _skill_path(value: str) -> str:
    try:
        return material_path(value)
    except HubRuntimeError:
        raise ValueError("Invalid skill material path") from None


def _unique_pairs(pairs: Any) -> dict[Any, Any]:
    result: dict[Any, Any] = {}
    for key, value in pairs:
        try:
            if key in result:
                raise ValueError("Duplicate mapping key")
            result[key] = value
        except TypeError as exc:
            raise ValueError("Unhashable mapping key") from exc
    return result


class _SkillLoader(yaml.SafeLoader):
    def __init__(self, stream: str) -> None:
        super().__init__(stream)
        self._active: set[str] = set()
        self._depth = self._count = 0

    def compose_node(self, parent: Any, index: Any) -> Any:
        event = self.peek_event()
        alias = isinstance(event, yaml.AliasEvent)
        anchor = getattr(event, "anchor", None)
        if alias and anchor in self._active:
            raise ValueError("Recursive YAML aliases are forbidden")
        self._depth += 1
        self._count += 1
        if self._depth > 64 or self._count > MAX_ANCHOR_BYTES:
            raise ValueError("YAML structure budget exceeded")
        if anchor and not alias:
            self._active.add(anchor)
        try:
            return super().compose_node(parent, index)
        finally:
            self._depth -= 1
            if anchor and not alias:
                self._active.discard(anchor)

    def construct_mapping(self, node: Any, deep: bool = False) -> dict[Any, Any]:
        self.flatten_mapping(node)
        return _unique_pairs(
            (self.construct_object(key, deep=deep), self.construct_object(value, deep=deep))
            for key, value in node.value
        )


def _json_value(value: Any, budget: list[int], depth: int = 0) -> Any:
    """Copy JSON without alias amplification, non-string keys, or nonfinite numbers."""
    budget[0] -= 1
    budget[1] -= 2
    if depth > 32 or min(budget) < 0:
        raise ValueError("JSON material budget exceeded")
    if isinstance(value, dict):
        if any(not isinstance(key, str) for key in value):
            raise ValueError("JSON object keys must be strings")
        return {
            _json_value(key, budget, depth + 1): _json_value(item, budget, depth + 1)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [_json_value(item, budget, depth + 1) for item in value]
    if value is not None and type(value) not in (str, bool, int, float):
        raise ValueError("Material is not JSON")
    encoded = json.dumps(value, ensure_ascii=False, allow_nan=False).encode("utf-8")
    budget[1] -= len(encoded)
    if budget[1] < 0:
        raise ValueError("JSON material budget exceeded")
    return value


def _metadata(raw: Any, directory_name: str) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("SKILL.md frontmatter must be a mapping")
    name = raw.get("name")
    if (not isinstance(name, str) or not 1 <= len(name) <= 64
            or re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", name) is None):
        raise ValueError("Invalid Agent Skills name")
    if name != directory_name:
        raise ValueError("Skill name must match its parent directory basename")
    description = raw.get("description")
    if (not isinstance(description, str) or not description.strip()
            or not 1 <= len(description) <= 1024):
        raise ValueError("Invalid Agent Skills description")
    for key in ("license", "compatibility", "allowed-tools"):
        if key in raw and not isinstance(raw[key], str):
            raise ValueError("Optional standard text fields must be strings")
    if "compatibility" in raw and not 1 <= len(raw["compatibility"]) <= 500:
        raise ValueError("Invalid Agent Skills compatibility")
    if "metadata" in raw:
        metadata = raw["metadata"]
        if not isinstance(metadata, dict) or any(
            not isinstance(key, str) or not isinstance(value, str)
            for key, value in metadata.items()
        ):
            raise ValueError("Agent Skills metadata must be string:string")
    budget = [MAX_ANCHOR_BYTES, 4 * MAX_ANCHOR_BYTES]
    result = _json_value(
        {key: value for key, value in raw.items() if key in _STANDARD_FIELDS}, budget,
    )
    # Extensions and experimental allowed-tools are data, never permission grants.
    for key, value in raw.items():
        if not isinstance(key, str) or key in _STANDARD_FIELDS:
            continue
        remaining = budget.copy()
        try:
            extension = _json_value({key: value}, remaining)
        except (ValueError, TypeError, RecursionError):
            continue
        result.update(extension)
        budget = remaining
    return result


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
    anchor = owned.get("SKILL.md")
    if anchor is None or len(anchor) > MAX_ANCHOR_BYTES:
        raise ValueError("A bounded, exact-case SKILL.md is required")
    try:
        text = anchor.decode("utf-8-sig")
    except UnicodeError as exc:
        raise ValueError("SKILL.md must be UTF-8") from exc
    lines = text.splitlines(keepends=True)
    if not lines or lines[0].rstrip("\r\n") != "---":
        raise ValueError("SKILL.md requires YAML frontmatter")
    end = next((index for index, line in enumerate(lines[1:], 1)
                if line.rstrip("\r\n") == "---"), None)
    if end is None:
        raise ValueError("SKILL.md frontmatter is not closed")
    try:
        raw = yaml.load("".join(lines[1:end]), Loader=_SkillLoader)
    except (yaml.YAMLError, ValueError, TypeError, RecursionError) as exc:
        raise ValueError("Invalid SKILL.md frontmatter") from exc
    metadata = _metadata(raw, directory_name)
    manifest = tuple(
        SkillFile(path, len(content), hash_bytes(content), _binary_hint(content))
        for path, content in sorted(owned.items())
    )
    return StandardSkill(
        metadata, "".join(lines[end + 1:]), manifest,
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
