"""Explicit draft preparation; the formal MCP connection validator stays exact."""
from __future__ import annotations

import json
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any

from pydantic import Field

from .managed_mcp_admission import MCP_CONFIG_PATH, McpCandidateArtifact, McpCandidateConfig, McpManagedServerConfig
from .managed_mcp_contracts import bounded_json_object
from .package_archive import MAX_PACKAGE_BYTES, hash_bytes, read_owned_file, reject_secret_material


class McpDraftArtifact(McpCandidateArtifact):
    sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")


class McpDraftConfig(McpCandidateConfig):
    program: McpDraftArtifact
    additional_program_artifacts: list[McpDraftArtifact] = Field(default_factory=list, max_length=32)


def draft_configuration(materials: Mapping[str, bytes]) -> McpDraftConfig | McpManagedServerConfig:
    raw = materials.get(MCP_CONFIG_PATH)
    if raw is None or len(raw) > 64 * 1024:
        raise ValueError("The fixed typed MCP configuration material is missing or oversized")
    body = bounded_json_object(json.loads(raw), 64 * 1024)
    if body.get("configuration_version") == 2:
        return McpManagedServerConfig.model_validate(body)
    config = McpDraftConfig.model_validate(body)
    artifacts = (config.program, *config.additional_program_artifacts)
    if len({item.path for item in artifacts}) != len(artifacts):
        raise ValueError("MCP program artifacts must have unique explicit paths")
    for artifact in artifacts:
        reject_secret_material(Path(artifact.path).as_posix())
    return config


def missing_program_pins(materials: Mapping[str, bytes]) -> list[dict[str, str]]:
    config = draft_configuration(materials)
    if isinstance(config, McpManagedServerConfig):
        return []
    return [{"path": item.path, "reason_code": "mcp_program_pin_required"}
            for item in (config.program, *config.additional_program_artifacts) if item.sha256 is None]


def prepare_configuration(materials: Mapping[str, bytes], *,
                          before_read: Callable[[], None]) -> tuple[dict[str, bytes], bool]:
    """Read only the explicitly declared artifacts; never discover imports or start a server."""
    draft = draft_configuration(materials)
    if isinstance(draft, McpManagedServerConfig):
        return dict(materials), False
    artifacts = (draft.program, *draft.additional_program_artifacts)
    if not any(item.sha256 is None for item in artifacts):
        McpCandidateConfig.model_validate(draft.model_dump(mode="json"))
        return dict(materials), False
    total = 0
    pinned: list[dict[str, str]] = []
    for artifact in artifacts:
        before_read()
        remaining = MAX_PACKAGE_BYTES - total
        if remaining <= 0:
            raise ValueError("MCP declared program artifacts exceed their combined byte budget")
        data = read_owned_file(Path(artifact.path), max_bytes=remaining)
        total += len(data)
        digest = hash_bytes(data)
        if artifact.sha256 is not None and artifact.sha256 != digest:
            raise ValueError("A declared MCP program pin changed; preparation does not silently rebind it")
        pinned.append({"path": artifact.path, "sha256": digest})
    body: dict[str, Any] = draft.model_dump(mode="json")
    body.update(program=pinned[0], additional_program_artifacts=pinned[1:])
    formal = McpCandidateConfig.model_validate(body)
    prepared = dict(materials)
    prepared[MCP_CONFIG_PATH] = json.dumps(formal.model_dump(mode="json"), ensure_ascii=False,
        allow_nan=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return prepared, True
