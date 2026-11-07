"""Standard protocol file provider.

Scans the sequence_protocol directory for sub-folders containing PROTOCOL.md
files and auto-registers them as AbilityProtocol instances.

A PROTOCOL.md file must contain a YAML front matter block (delimited by ---)
with all required fields. Folders without PROTOCOL.md or with invalid front
matter are silently skipped (treated as drafts for LLM to fix).
"""

from __future__ import annotations

import logging
from pathlib import Path
from typing import Any

from ..contracts import (
    AbilityProtocol,
    ProtocolBinding,
    ProtocolDisclosure,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
)
from .registry import AbilityProtocolProvider

_logger = logging.getLogger(__name__)

# ---------------------------------------------------------------------------
# Lightweight YAML front matter parser
# ---------------------------------------------------------------------------


def _parse_yaml_front_matter(text: str) -> dict[str, Any]:
    """Parse a simple YAML front matter block into a Python dict.

    Supports: scalars (str / bool / int / float / null), lists (- item),
    nested mappings (indented), folded (>), and literal (|) block scalars.
    Does NOT support: anchors, aliases, tags, flow collections, or complex
    multi-document streams.  Designed specifically for PROTOCOL.md front matter.
    """
    lines = text.splitlines()
    return _parse_mapping(_LineIterator(lines))


class _LineIterator:
    def __init__(self, lines: list[str]) -> None:
        self._lines = lines
        self._index = 0

    def peek(self) -> str | None:
        if self._index >= len(self._lines):
            return None
        return self._lines[self._index]

    def advance(self) -> str | None:
        line = self.peek()
        if line is not None:
            self._index += 1
        return line

    def pos(self) -> int:
        return self._index


def _indent(line: str) -> int:
    stripped = line.lstrip(" ")
    return len(line) - len(stripped)


def _parse_mapping(it: _LineIterator, base_indent: int = 0) -> dict[str, Any]:
    result: dict[str, Any] = {}
    while True:
        line = it.peek()
        if line is None:
            break
        current_indent = _indent(line)
        if current_indent < base_indent:
            break
        if current_indent > base_indent:
            # Should not happen in a well-formed mapping
            it.advance()
            continue
        stripped = line[current_indent:]
        if stripped.startswith("#") or stripped == "":
            it.advance()
            continue
        # Check for explicit mapping key
        if ":" in stripped:
            key, _, rest = stripped.partition(":")
            key = key.strip()
            rest = rest.strip()
            it.advance()
            if rest == "" or rest == "|" or rest == ">":
                # Block scalar or nested mapping / list
                value = _parse_value(it, current_indent, rest)
            else:
                value = _scalar_value(rest)
            result[key] = value
        else:
            it.advance()
    return result


def _parse_value(
    it: _LineIterator,
    base_indent: int,
    hint: str,
) -> Any:
    if hint in ("|", ">"):
        return _parse_block_scalar(it, base_indent, hint == "|")
    # Look ahead to determine if it's a list or nested mapping
    while True:
        line = it.peek()
        if line is None:
            return ""
        indent = _indent(line)
        if indent <= base_indent:
            return ""
        stripped = line[indent:]
        if stripped.startswith("#") or stripped == "":
            it.advance()
            continue
        if stripped.startswith("- "):
            return _parse_list(it, base_indent)
        if ":" in stripped:
            return _parse_mapping(it, indent)
        return _scalar_value(stripped)


def _parse_list(it: _LineIterator, base_indent: int) -> list[Any]:
    result: list[Any] = []
    while True:
        line = it.peek()
        if line is None:
            break
        indent = _indent(line)
        if indent < base_indent:
            break
        stripped = line[indent:]
        if stripped.startswith("#") or stripped == "":
            it.advance()
            continue
        if not stripped.startswith("- "):
            break
        it.advance()
        item_text = stripped[2:].strip()
        if item_text == "" or item_text == "|" or item_text == ">":
            value = _parse_value(it, indent, item_text)
        elif ":" in item_text:
            # Inline mapping on list item like "- key: value"
            # Treat as a nested mapping
            value = {item_text.split(":", 1)[0].strip(): _scalar_value(item_text.split(":", 1)[1].strip())}
            # Check for continuation lines at higher indent
            nested = _parse_mapping(it, indent + 2)
            if nested:
                value.update(nested)
        else:
            value = _scalar_value(item_text)
        result.append(value)
    return result


def _parse_block_scalar(
    it: _LineIterator,
    base_indent: int,
    keep_newlines: bool,
) -> str:
    lines: list[str] = []
    child_indent: int | None = None
    while True:
        line = it.peek()
        if line is None:
            break
        indent = _indent(line)
        if indent <= base_indent:
            break
        if child_indent is None:
            child_indent = indent
        if indent < (child_indent or 0):
            break
        it.advance()
        lines.append(line[child_indent:])
    if keep_newlines:
        return "\n".join(lines) + "\n"
    # Folded: join with spaces, collapse blank lines to newlines
    parts: list[str] = []
    for text in lines:
        if text.strip() == "":
            parts.append("\n")
        else:
            parts.append(text)
    result = " ".join(parts)
    # Collapse multiple newlines
    while "\n\n\n" in result:
        result = result.replace("\n\n\n", "\n\n")
    return result.strip()


def _scalar_value(text: str) -> Any:
    text = text.strip()
    if text == "null" or text == "~":
        return None
    if text == "true" or text == "True":
        return True
    if text == "false" or text == "False":
        return False
    # Quoted string
    if (text.startswith('"') and text.endswith('"')) or (
        text.startswith("'") and text.endswith("'")
    ):
        return text[1:-1]
    # Integer
    try:
        if text.isdigit() or (text.startswith("-") and text[1:].isdigit()):
            return int(text)
    except ValueError:
        pass
    # Float
    try:
        return float(text)
    except ValueError:
        pass
    return text


def _extract_front_matter(path: Path) -> tuple[dict[str, Any], str] | None:
    """Extract YAML front matter and body from a PROTOCOL.md file.

    Returns (front_matter_dict, body_text) or None if no valid front matter.
    """
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        _logger.warning("Cannot read protocol file: %s", path)
        return None

    if not raw.startswith("---"):
        _logger.warning("Protocol file missing front matter: %s", path)
        return None

    # Find closing ---
    end = raw.find("---", 3)
    if end == -1:
        _logger.warning("Protocol file has unclosed front matter: %s", path)
        return None

    front_text = raw[3:end].strip()
    body = raw[end + 3 :].strip()

    if not front_text:
        _logger.warning("Protocol file has empty front matter: %s", path)
        return None

    try:
        front_matter = _parse_yaml_front_matter(front_text)
    except Exception as exc:
        _logger.warning(
            "Failed to parse front matter in %s: %s", path, exc
        )
        return None

    return front_matter, body


# ---------------------------------------------------------------------------
# Front matter → AbilityProtocol conversion
# ---------------------------------------------------------------------------

_NODE_TYPE_MAP: dict[str, ProtocolNodeType] = {
    "tool": ProtocolNodeType.TOOL,
    "mcp": ProtocolNodeType.MCP,
    "skill": ProtocolNodeType.SKILL,
    "script": ProtocolNodeType.SCRIPT,
    "protocol": ProtocolNodeType.PROTOCOL,
    "llm_step": ProtocolNodeType.LLM_STEP,
    "condition": ProtocolNodeType.CONDITION,
    "frontend": ProtocolNodeType.FRONTEND,
    "memory": ProtocolNodeType.MEMORY,
    "output": ProtocolNodeType.OUTPUT,
    "policy": ProtocolNodeType.POLICY,
}

_INTERFACE_KIND_MAP: dict[str, ProtocolInterfaceKind] = {
    "tool": ProtocolInterfaceKind.TOOL,
    "mcp": ProtocolInterfaceKind.MCP,
    "skill": ProtocolInterfaceKind.SKILL,
    "script": ProtocolInterfaceKind.SCRIPT,
    "frontend": ProtocolInterfaceKind.FRONTEND,
    "memory": ProtocolInterfaceKind.MEMORY,
}


def _build_protocol_from_front_matter(
    front_matter: dict[str, Any],
    protocol_dir: Path,
    body: str = "",
    *,
    source_protocol_md: str | None = None,
) -> AbilityProtocol | None:
    """Build an AbilityProtocol from parsed front matter data.

    Returns None if required fields are missing or invalid.
    """
    try:
        protocol_id = str(front_matter["protocol_id"]).strip()
        protocol_name = str(front_matter["protocol_name"]).strip()
        version = str(front_matter.get("version", "0.1.0")).strip()
        description = str(front_matter["description"]).strip()
        disclosure_raw = str(front_matter.get("disclosure", "on_request")).strip()
        entry_node = str(front_matter["entry_node"]).strip()
        raw_nodes: list[dict[str, Any]] = list(front_matter.get("nodes", []))
        raw_bindings: list[dict[str, Any]] = list(front_matter.get("bindings", []))
    except (KeyError, TypeError, ValueError) as exc:
        _logger.warning(
            "Protocol %s missing required front matter field: %s",
            protocol_dir.name,
            exc,
        )
        return None

    if not protocol_id or not protocol_name or not description or not entry_node:
        _logger.warning(
            "Protocol %s has empty required fields", protocol_dir.name
        )
        return None

    # Disclosure
    try:
        disclosure = ProtocolDisclosure(disclosure_raw)
    except ValueError:
        disclosure = ProtocolDisclosure.ON_REQUEST

    # Nodes
    nodes: list[ProtocolNode] = []
    for raw_node in raw_nodes:
        node = _build_node(raw_node)
        if node is None:
            _logger.warning(
                "Protocol %s has invalid node, skipping", protocol_id
            )
            return None
        nodes.append(node)

    if not nodes:
        _logger.warning("Protocol %s has no nodes", protocol_id)
        return None

    # Bindings
    bindings: list[ProtocolBinding] = []
    for raw_binding in raw_bindings:
        binding = _build_binding(raw_binding)
        if binding is None:
            _logger.warning(
                "Protocol %s has invalid binding, skipping", protocol_id
            )
            return None
        bindings.append(binding)

    # Optional fields
    allow_normal_users = bool(front_matter.get("allow_normal_users", False))
    group_id = str(front_matter.get("group_id", "")).strip() or None
    when_to_use = str(front_matter.get("when_to_use", "")).strip()
    when_not_to_use = str(front_matter.get("when_not_to_use", "")).strip()
    output_contract = str(front_matter.get("output_contract", "")).strip()
    repair_notes = str(front_matter.get("repair_notes", "")).strip()
    raw_metadata = front_matter.get("metadata") or {}
    raw_frontend_fields = front_matter.get("frontend_fields") or {}
    if not isinstance(raw_metadata, dict) or not isinstance(
        raw_frontend_fields,
        dict,
    ):
        _logger.warning(
            "Protocol %s metadata/frontend_fields must be mappings",
            protocol_id,
        )
        return None
    metadata = dict(raw_metadata)
    metadata.update(
        {
            # This is a package-logical locator, not an installation path.
            "source_protocol_md": source_protocol_md
            or f"{protocol_dir.name}/PROTOCOL.md",
            "registration_prompt": _registration_prompt(
                protocol_id=protocol_id,
                protocol_name=protocol_name,
                description=description,
                when_to_use=when_to_use,
                when_not_to_use=when_not_to_use,
            ),
            "protocol_markdown": body,
        }
    )
    tags: list[str] = [
        str(t).strip()
        for t in front_matter.get("tags", [])
        if str(t).strip()
    ]

    # Allowed node types
    allowed_raw = front_matter.get("allowed_node_types")
    if allowed_raw and isinstance(allowed_raw, list):
        allowed_node_types = tuple(
            _NODE_TYPE_MAP[str(t).strip().lower()]
            for t in allowed_raw
            if str(t).strip().lower() in _NODE_TYPE_MAP
        )
    else:
        allowed_node_types = tuple(ProtocolNodeType)

    try:
        return AbilityProtocol(
            protocol_id=protocol_id,
            protocol_name=protocol_name,
            version=version,
            description=description,
            disclosure=disclosure,
            group_id=group_id,
            entry_node=entry_node,
            nodes=nodes,
            bindings=bindings,
            allowed_node_types=allowed_node_types,
            when_to_use=when_to_use,
            when_not_to_use=when_not_to_use,
            output_contract=output_contract,
            repair_notes=repair_notes,
            allow_normal_users=allow_normal_users,
            frontend_fields=dict(raw_frontend_fields),
            metadata=metadata,
            tags=tags,
        )
    except Exception as exc:
        _logger.warning(
            "Protocol %s failed validation: %s", protocol_id, exc
        )
        return None


def _build_node(raw: dict[str, Any]) -> ProtocolNode | None:
    try:
        node_id = str(raw["node_id"]).strip()
        node_type_raw = str(raw["node_type"]).strip().lower()
        title = str(raw["title"]).strip()
        description = str(raw.get("description", "")).strip()
    except (KeyError, TypeError, ValueError):
        return None

    if not node_id or not title:
        return None

    node_type = _NODE_TYPE_MAP.get(node_type_raw)
    if node_type is None:
        return None

    instruction = str(raw.get("instruction", "")).strip() or None
    interface_ref = _build_interface_ref(raw.get("interface_ref"))
    raw_frontend_fields = raw.get("frontend_fields") or {}
    raw_metadata = raw.get("metadata") or {}
    if not isinstance(raw_frontend_fields, dict) or not isinstance(
        raw_metadata,
        dict,
    ):
        return None

    try:
        return ProtocolNode(
            node_id=node_id,
            node_type=node_type,
            title=title,
            description=description,
            interface_ref=interface_ref,
            instruction=instruction,
            frontend_fields=dict(raw_frontend_fields),
            metadata=dict(raw_metadata),
        )
    except (TypeError, ValueError):
        return None


def _registration_prompt(
    *,
    protocol_id: str,
    protocol_name: str,
    description: str,
    when_to_use: str,
    when_not_to_use: str,
) -> str:
    parts = [
        f"{protocol_name} [{protocol_id}]: {description}",
    ]
    if when_to_use:
        parts.append(f"Use when: {when_to_use}")
    if when_not_to_use:
        parts.append(f"Do not use when: {when_not_to_use}")
    return " ".join(" ".join(part.split()) for part in parts).strip()


def _build_interface_ref(raw: Any) -> ProtocolInterfaceRef | None:
    if raw is None or not isinstance(raw, dict):
        return None
    try:
        kind_raw = str(raw["kind"]).strip().lower()
        ref_id = str(raw["ref_id"]).strip()
    except (KeyError, TypeError, ValueError):
        return None
    kind = _INTERFACE_KIND_MAP.get(kind_raw)
    if kind is None or not ref_id:
        return None
    display_name = str(raw.get("display_name", "")).strip() or None
    registry_hint = str(raw.get("registry_hint", "")).strip() or None
    return ProtocolInterfaceRef(
        kind=kind,
        ref_id=ref_id,
        display_name=display_name,
        registry_hint=registry_hint,
    )


def _build_binding(raw: dict[str, Any]) -> ProtocolBinding | None:
    try:
        from_node = str(raw["from_node"]).strip()
        to_node = str(raw["to_node"]).strip()
    except (KeyError, TypeError, ValueError):
        return None
    if not from_node or not to_node:
        return None
    label = str(raw.get("label", "")).strip() or None
    condition = str(raw.get("condition", "")).strip() or None
    is_default = bool(raw.get("is_default", False))
    return ProtocolBinding(
        from_node=from_node,
        to_node=to_node,
        label=label,
        condition=condition,
        is_default=is_default,
    )


# ---------------------------------------------------------------------------
# StandardProtocolFileProvider
# ---------------------------------------------------------------------------


class StandardProtocolFileProvider:
    """Scans a directory for standard protocol folders and auto-registers them.

    Each sub-folder that contains a valid PROTOCOL.md file is treated as a
    standard ability protocol.  Folders without PROTOCOL.md or with invalid
    front matter are silently skipped (they are considered drafts for LLM).
    """

    def __init__(
        self,
        root: str | Path,
        *,
        provider_id: str = "standard_protocols",
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.root = Path(root)
        self.provider_id = provider_id

    def load(self) -> tuple[AbilityProtocol, ...]:
        if not self.root.exists() or not self.root.is_dir():
            return ()

        protocols: list[AbilityProtocol] = []
        seen_ids: set[str] = set()

        for directory in sorted(
            item for item in self.root.iterdir() if item.is_dir()
        ):
            # Skip Python package internals
            if directory.name.startswith("__"):
                continue

            proto_md = directory / "PROTOCOL.md"
            if not proto_md.exists():
                continue

            result = _extract_front_matter(proto_md)
            if result is None:
                _logger.info(
                    "Skipping protocol folder %s (no valid front matter)",
                    directory.name,
                )
                continue

            front_matter, body = result
            protocol = _build_protocol_from_front_matter(
                front_matter,
                directory,
                body,
                source_protocol_md=(
                    (directory.relative_to(self.root) / "PROTOCOL.md").as_posix()
                ),
            )
            if protocol is None:
                _logger.info(
                    "Skipping protocol folder %s (invalid front matter)",
                    directory.name,
                )
                continue

            if protocol.protocol_id in seen_ids:
                _logger.warning(
                    "Duplicate protocol_id %s in folder %s, skipping",
                    protocol.protocol_id,
                    directory.name,
                )
                continue

            seen_ids.add(protocol.protocol_id)
            protocols.append(protocol)

        return tuple(protocols)


# ---------------------------------------------------------------------------
# AbilityProtocolProvider adapter
# ---------------------------------------------------------------------------


class StandardProtocolProviderAdapter(AbilityProtocolProvider):
    """Wraps StandardProtocolFileProvider as an AbilityProtocolProvider."""

    def __init__(
        self,
        file_provider: StandardProtocolFileProvider,
    ) -> None:
        self._file_provider = file_provider

    @property
    def provider_id(self) -> str:
        return self._file_provider.provider_id

    def load(self) -> tuple[AbilityProtocol, ...]:
        return self._file_provider.load()
