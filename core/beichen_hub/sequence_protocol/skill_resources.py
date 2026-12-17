"""Progressive resource reads from the original current managed Skill, never a filesystem grant."""
from __future__ import annotations

import json
from typing import Any

from core.shared.project_bound_skill_wire import bound_skill_package

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..capabilities.tool_package_storage import load_tool_candidate
from ..contracts import CapabilityDefinition, CapabilitySideEffect
from ..errors import HubRuntimeError
from .material_execution import material_execution_ref, read_material
from .package_archive import material_path
from .standard_skill_package import read_owned_standard_skill


_DENIED = "beichen.sequence_skill_resource_unavailable"
_MAX_LINES = 200


def read_standard_resource(skill, *, path, start_line, version, budget_bytes):
    path = material_path(path)
    if type(start_line) is not int or not 1 <= start_line <= 1_000_000:
        raise ValueError("Invalid Skill resource page")
    entry = next((entry for entry in skill.manifest if entry.path == path), None)
    if entry is None or path == "SKILL.md" or path == skill.metadata.get("metadata", {}).get("yichen-flow"):
        raise ValueError("Only owned, non-anchor, non-graph resources can be read here")
    result = {"path": entry.path, "size_bytes": entry.size, "sha256": entry.sha256,
              "binary": entry.binary, "version": version}
    if entry.binary:
        return {**result, "status": "binary_metadata_only"}
    try:
        lines = skill.resource(path).decode("utf-8-sig").splitlines(keepends=True)
    except UnicodeDecodeError:
        return {**result, "status": "binary_metadata_only", "binary": True}
    output = []
    for line in lines[start_line - 1:start_line - 1 + _MAX_LINES]:
        cost = len(json.dumps(line, ensure_ascii=False).encode("utf-8"))
        if cost > budget_bytes:
            if not output:
                return {**result, "status": "line_too_large",
                        "next_line": start_line + 1 if start_line < len(lines) else None}
            break
        output.append(line)
        budget_bytes -= cost
    end = start_line - 1 + len(output)
    return {**result, "status": "text", "text": "".join(output),
            "next_line": end + 1 if end < len(lines) else None}


class SkillResourceReader:
    def __init__(self, author: Any, skill_owner: Any) -> None:
        self.author, self.skill_owner = author, skill_owner

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        try:
            request = self.skill_owner.service.current_skill_material(context)
            if set(arguments) - {"path", "start_line"}:
                raise ValueError("Unexpected Skill resource input")
            if request.skill_candidate_id is None:
                raise ValueError("Missing original Skill candidate")
            definition, manifest, _ = load_tool_candidate(self.author.store, request.skill_candidate_id)
            if not self._current(definition, request, context):
                raise ValueError("The current Skill cannot read this resource")
            if bound_skill_package(definition.package_id):
                # A project attachment can read its current registered tree, never a generic material address.
                head = self.author.read_current_owned_head(definition.package_id, ToolBindingKind.SKILL)
                if (head is None or head.candidate_id != request.skill_candidate_id
                        or head.manifest != manifest or not manifest.content_complete or head.definition != definition):
                    raise ValueError("The original project Skill is no longer current")
                files = head.materials
            else:
                definition, _, files = read_material(self.author, material_execution_ref(definition, manifest))
            skill = read_owned_standard_skill(definition, files)
            if skill is None:
                raise ValueError("Original Skill resource is not a standard package")
            result = read_standard_resource(skill, path=arguments["path"],
                start_line=arguments.get("start_line", 1), version=definition.version,
                budget_bytes=context.read_payload_budget_bytes(12 * 1024))
            if not self._current(definition, request, context):
                raise ValueError("The original Skill material changed before disclosure")
            return result
        except (ValueError, KeyError, TypeError, OSError, HubRuntimeError):
            raise HubRuntimeError(_DENIED, "The current managed Skill cannot read this resource.") from None

    def _current(self, definition: Any, request: Any, context: ToolExecutionContext) -> bool:
        return (definition.binding.ref_id == request.binding_ref
                and definition.binding.version == request.version and definition.binding.definition_hash == request.sha256
                and self.skill_owner.service.current_skill_material(context) == request
                and self.skill_owner.allows_current_use(definition, context))


def skill_resource_registration(author: Any, skill_owner: Any) -> CapabilityRegistration:
    return CapabilityRegistration(definition=CapabilityDefinition(
        capability_id="beichen.sequence.read_skill_resource", llm_name="beichen_sequence_read_skill_resource",
        description="Read one exact relative resource from the current standard Skill after activation. "
                    "Binary resources return metadata only. This tool cannot access other roots, re-read the "
                    "Skill's instruction/graph, run scripts or grant permissions.",
        input_schema={"type": "object", "properties": {"path": {"type": "string", "minLength": 1, "maxLength": 512},
                      "start_line": {"type": "integer", "minimum": 1, "maximum": 1_000_000}},
                      "required": ["path"], "additionalProperties": False},
        output_schema={"type": "object"}, strict=False, side_effect=CapabilitySideEffect.READ,
    ), handler=SkillResourceReader(author, skill_owner))


class SkillResourceProvider:
    provider_id = "beichen.sequence_skill_resources"

    def __init__(self, author: Any, skill_owner: Any) -> None:
        self.registration = skill_resource_registration(author, skill_owner)

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (self.registration,)
