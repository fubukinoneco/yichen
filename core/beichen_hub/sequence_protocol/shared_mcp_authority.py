"""Passive exact-head resolution for the shared MCP execution owner."""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from ..capabilities.tool_package_author import ToolPackageAuthor
from ..contracts import canonical_json_hash
from .caller_access import CallerAccessFlags, CallerAccessTarget
from .managed_mcp_contracts import AcceptedMcpTool
from .managed_mcp_owner import ManagedMcpHandler, ManagedMcpOwner


def accepted_mcp_version(candidate_id, accepted, target) -> str:
    return canonical_json_hash(["sequence.mcp.accepted-version.v1", candidate_id, accepted.definition_hash, target.binding_hash])


@dataclass(frozen=True, slots=True)
class _AcceptedTarget:
    package_id: str
    package_version: str
    resource_sha256: str
    label: str
    target: AcceptedMcpTool = field(repr=False)
    registration_revision: int = field(repr=False)
    version_sha256: str = field(repr=False)

    def offer(self) -> dict[str, Any]:
        # Neither transport/environment configuration nor owner receipt enters
        # the caller's tool description or becomes a process launch input.
        return {"package_id": self.package_id, "version": self.package_version,
                "resource_sha256": self.resource_sha256, "label": self.label,
                "tool_name": self.target.tool_name, "input_schema": self.target.input_schema,
                "timeout_seconds": self.target.connection.timeout_seconds}


class SharedMcpTargets:
    """Live reads of the original tool author, never a second registration table."""

    def __init__(self, author: ToolPackageAuthor, owner: ManagedMcpOwner, runtime_state, *, access=None) -> None:
        if author.binding_resolver.mcp_owner is not owner:
            raise ValueError("Shared MCP must use the original installed owner")
        self._author, self._owner = author, owner
        self._access = (access if access is not None else
                        runtime_state.create_sequence_caller_access_store(resolve_defaults=self._defaults))

    def _defaults(self, target: CallerAccessTarget) -> CallerAccessFlags | None:
        if target.kind != "mcp" or self._author.read_current_mcp_head(target.id) is None:
            return None
        return CallerAccessFlags(beichen=True, workbench=True)

    def resolve(self, package_id: str, *, surface: str,
                expected_sha256: str | None = None) -> _AcceptedTarget | None:
        if surface not in {"discovery", "use"} or (surface == "use" and expected_sha256 is None):
            return None
        head = self._author.read_current_mcp_head(package_id)
        if head is None:
            return None
        access_target = CallerAccessTarget(kind="mcp", id=package_id)
        if not self._access.allows("workbench", access_target, surface):
            return None
        resolution = self._owner.resolve(definition=head.definition, manifest=head.manifest,
                                         materials=head.materials, context=None)
        handler = resolution.handler
        if (not resolution.execution_admissible or not isinstance(handler, ManagedMcpHandler)
                or handler.owner is not self._owner or resolution.effect_profile is None
                or self._author.derive_definition(head.definition, head.manifest, resolution.effect_profile) != head.accepted):
            return None
        target = handler.target
        resource_hash = canonical_json_hash({
            "surface": "sequence.shared.mcp.v1", "package_id": package_id,
            "version": head.definition.version, "candidate_id": head.candidate_id,
            "manifest_hash": head.manifest.manifest_hash, "accepted_hash": head.accepted.definition_hash,
            "head_revision": head.revision, "registration_id": head.registration_id,
            "binding": head.definition.binding.model_dump(mode="json"), "target_hash": target.binding_hash,
        })
        if expected_sha256 is not None and resource_hash != expected_sha256:
            return None
        if self._author.read_current_mcp_head(package_id) != head:
            return None
        return _AcceptedTarget(package_id, head.definition.version, resource_hash, head.definition.display_name,
                               target, head.revision, accepted_mcp_version(head.candidate_id, head.accepted, target))

    def offers(self) -> list[dict[str, Any]]:
        registry = self._author.registry
        if registry is None:
            return []
        results: list[dict[str, Any]] = []
        for entry in sorted(registry.directory_inventory(), key=lambda item: item.capability_id):
            if not entry.capability_id.startswith("user.tools.") or not entry.enabled or not entry.llm_callable:
                continue
            try:
                target = self.resolve(entry.capability_id, surface="discovery")
            except Exception:
                continue
            if target is not None:
                results.append(target.offer())
            if len(results) >= 32:
                break
        return results
