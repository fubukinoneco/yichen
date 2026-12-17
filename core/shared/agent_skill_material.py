"""Passive Agent Skills frontmatter. This does not confer use or file access."""
from __future__ import annotations

import json
from pathlib import PurePosixPath
import re
from typing import Any

import yaml


MAX_ANCHOR_BYTES = 64 * 1024
_STANDARD_FIELDS = {"name", "description", "license", "compatibility", "metadata", "allowed-tools"}


def unique_pairs(pairs: Any) -> dict[Any, Any]:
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
    def __init__(self, stream: str, *, max_nodes: int) -> None:
        super().__init__(stream)
        self._active: set[str] = set()
        self._depth = self._count = 0
        self._max_nodes = max_nodes
        self._merge_items = max_nodes

    def compose_node(self, parent: Any, index: Any) -> Any:
        event = self.peek_event()
        alias = isinstance(event, yaml.AliasEvent)
        anchor = getattr(event, "anchor", None)
        if alias and anchor in self._active:
            raise ValueError("Recursive YAML aliases are forbidden")
        self._depth += 1
        self._count += 1
        if self._depth > 64 or self._count > self._max_nodes:
            raise ValueError("YAML structure budget exceeded")
        if anchor and not alias:
            self._active.add(anchor)
        try:
            return super().compose_node(parent, index)
        finally:
            self._depth -= 1
            if anchor and not alias:
                self._active.discard(anchor)

    def flatten_mapping(self, node: Any) -> None:
        # Charge copied members before SafeLoader expands any merge aliases.
        for key, value in node.value:
            if key.tag != "tag:yaml.org,2002:merge":
                continue
            sources = value.value if isinstance(value, yaml.SequenceNode) else (value,)
            for source in sources:
                if isinstance(source, yaml.MappingNode):
                    self.flatten_mapping(source)
                    self._merge_items -= len(source.value)
                    if self._merge_items < 0:
                        raise ValueError("YAML merge budget exceeded")
        super().flatten_mapping(node)

    def construct_mapping(self, node: Any, deep: bool = False) -> dict[Any, Any]:
        self.flatten_mapping(node)
        return unique_pairs(
            (self.construct_object(key, deep=deep), self.construct_object(value, deep=deep))
            for key, value in node.value
        )


def bounded_json_value(value: Any, budget: list[int], depth: int = 0) -> Any:
    """Copy JSON without alias amplification, non-string keys, or nonfinite numbers."""
    budget[0] -= 1
    budget[1] -= 2
    if depth > 32 or min(budget) < 0:
        raise ValueError("JSON material budget exceeded")
    if isinstance(value, dict):
        if any(not isinstance(key, str) for key in value):
            raise ValueError("JSON object keys must be strings")
        return {bounded_json_value(key, budget, depth + 1): bounded_json_value(item, budget, depth + 1)
                for key, item in value.items()}
    if isinstance(value, list):
        return [bounded_json_value(item, budget, depth + 1) for item in value]
    if value is not None and type(value) not in (str, bool, int, float):
        raise ValueError("Material is not JSON")
    encoded = json.dumps(value, ensure_ascii=False, allow_nan=False).encode("utf-8")
    budget[1] -= len(encoded)
    if budget[1] < 0:
        raise ValueError("JSON material budget exceeded")
    return value


def _metadata(raw: Any, directory_name: str, max_anchor_bytes: int) -> dict[str, Any]:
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
    budget = [max_anchor_bytes, 4 * max_anchor_bytes]
    result = bounded_json_value({key: value for key, value in raw.items() if key in _STANDARD_FIELDS}, budget)
    # Extensions and experimental allowed-tools are data, never permission grants.
    for key, value in raw.items():
        if not isinstance(key, str) or key in _STANDARD_FIELDS:
            continue
        remaining = budget.copy()
        try:
            extension = bounded_json_value({key: value}, remaining)
        except (ValueError, TypeError, RecursionError):
            continue
        result.update(extension)
        budget = remaining
    return result


def read_skill_text(anchor: bytes | None, *, directory_name: str,
                    max_anchor_bytes: int = MAX_ANCHOR_BYTES) -> tuple[dict[str, Any], str]:
    if anchor is None or len(anchor) > max_anchor_bytes:
        raise ValueError("A bounded, exact-case SKILL.md is required")
    try:
        lines = anchor.decode("utf-8-sig").splitlines(keepends=True)
    except UnicodeError as exc:
        raise ValueError("SKILL.md must be UTF-8") from exc
    if not lines or lines[0].rstrip("\r\n") != "---":
        raise ValueError("SKILL.md requires YAML frontmatter")
    end = next((index for index, line in enumerate(lines[1:], 1) if line.rstrip("\r\n") == "---"), None)
    if end is None:
        raise ValueError("SKILL.md frontmatter is not closed")
    try:
        raw = yaml.load("".join(lines[1:end]), Loader=lambda stream: _SkillLoader(stream, max_nodes=max_anchor_bytes))
    except (yaml.YAMLError, ValueError, TypeError, RecursionError) as exc:
        raise ValueError("Invalid SKILL.md frontmatter") from exc
    return _metadata(raw, directory_name, max_anchor_bytes), "".join(lines[end + 1:])


def reject_secret_material(path: str) -> None:
    names = {part.casefold() for part in PurePosixPath(path).parts}
    if any(name in {".env", "id_rsa", "id_ed25519", "credentials.json", "secrets.json"}
           or name.startswith(".env.") or name.endswith((".p12", ".pfx", ".key")) for name in names):
        raise ValueError("Declared credential material cannot be carried; declare an external secret requirement")
