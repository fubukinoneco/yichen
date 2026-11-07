from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.provider import CapabilityHandlerResult, ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    OwnerBindingResolution, OwnerEffectProfile, ToolBindingIssue,
    MaterialExecutionRef, ToolPackageDefinition, ToolPackageManifest,
)
from ..capabilities.tool_package_provider import OwnedToolBindingHandler
from ..contracts import AbilityProtocol, CapabilityAccessProfile, CapabilitySideEffect, canonical_json_hash, utc_now
from ..contracts.managed_child import ManagedChildAdmission, ManagedSkillChildRequest
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from ..managed_child import ManagedChildService
from .dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus
from .managed_async_contract import runtime_envelope
from .managed_skill_material import ManagedSkillMaterial
from .runtime import ProtocolRuntime


SKILL_OWNER_ID = "beichen.skill.agent_runner"


class ManagedSkillOwner:
    def __init__(self, *, service: ManagedChildService, runtime: ProtocolRuntime) -> None:
        self.service, self.runtime = service, runtime
        self.effect_profile = OwnerEffectProfile(side_effect=CapabilitySideEffect.EXTERNAL,
            access_profile=CapabilityAccessProfile.EFFECTFUL, timeout_seconds=195.0)

    def resolve(self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                materials: Mapping[str, bytes], context: ToolExecutionContext | None) -> OwnerBindingResolution:
        binding = definition.binding
        try:
            material = ManagedSkillMaterial.from_package(definition, manifest, materials)
            if binding.definition_hash != material.definition_hash:
                raise ValueError("Skill requires its complete declared exact owned tree pin")
        except (ValueError, KeyError, UnicodeError):
            return OwnerBindingResolution(False, True, False, issues=(ToolBindingIssue(
                "skill_material_or_async_contract_invalid", binding.ref_id,
                "Skill requires a complete bounded UTF-8 owned tree pin and an explicit async run/resume envelope."),))
        issues: list[ToolBindingIssue] = []
        catalog = context.catalog_snapshot if context is not None else None
        for dependency in binding.dependencies:
            if dependency.kind == "owner_runtime" and dependency.ref_id == SKILL_OWNER_ID and dependency.version in {None, "v1"} and dependency.definition_hash is None:
                continue
            tool = next((item for item in catalog.capabilities if item.capability_id == dependency.ref_id), None) if catalog else None
            if (dependency.kind != "tool" or tool is None or dependency.version is not None
                    or dependency.definition_hash is None or tool.definition_hash != dependency.definition_hash
                    or not tool.enabled):
                issues.append(ToolBindingIssue("skill_dependency_unresolved", dependency.ref_id,
                    "The actual current tool or runtime owner cannot satisfy this declared dependency; Skill text grants no access."))
        for requirement in manifest.requirements:
            if requirement.kind != "owner_runtime" or requirement.requirement_id != SKILL_OWNER_ID:
                issues.append(ToolBindingIssue("skill_requirement_unresolved", requirement.requirement_id,
                    "The declared external dependency has no verified existing owner."))
        if issues:
            return OwnerBindingResolution(False, True, False, issues=tuple(issues))
        handler = _ManagedSkillHandler(self, definition, manifest, material.instructions,
                                      material.materials, material.input_schema, material.output_schema)
        return OwnerBindingResolution(True, True, True, effect_profile=self.effect_profile, handler=handler)


@dataclass(frozen=True, slots=True)
class _ManagedSkillHandler:
    owner: ManagedSkillOwner
    definition: ToolPackageDefinition
    manifest: ToolPackageManifest
    instructions: str
    materials: dict[str, str]
    input_schema: dict[str, Any]
    output_schema: dict[str, Any]
    material_ref: MaterialExecutionRef | None = None

    def node_contract(self) -> tuple[dict[str, Any], dict[str, Any]]:
        return self.input_schema, self.output_schema

    def _protocol(self) -> AbilityProtocol:
        metadata = {"owner_binding": self.definition.binding.model_dump(mode="json"),
                    "owner_binding_hash": _binding_hash(self.definition, self.manifest)}
        if self.material_ref is not None:
            metadata["material_execution_ref"] = self.material_ref.model_dump(mode="json")
        return AbilityProtocol.model_validate({
            "protocol_id": self.definition.package_id, "protocol_name": self.definition.display_name,
            "version": self.definition.version, "description": self.definition.description,
            "entry_node": "skill", "nodes": [
                {"node_id": "skill", "node_type": "skill", "title": self.definition.display_name,
                 "interface_ref": {"kind": "skill", "ref_id": self.definition.binding.ref_id},
                 "metadata": metadata},
                {"node_id": "done", "node_type": "output", "title": "Result"},
            ], "bindings": [{"from_node": "skill", "to_node": "done"}],
            "metadata": {"input_schema": self.input_schema, "output_schema": self.output_schema,
                         "managed_tool_binding_hash": _binding_hash(self.definition, self.manifest)},
        })

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        protocol = self._protocol()
        binding_hash = _binding_hash(self.definition, self.manifest)
        if "resume_invocation_id" in arguments:
            result = self.owner.runtime.resume_owned(protocol, arguments["resume_invocation_id"],
                owner_context=context, owner_binding_hash=binding_hash,
                execution_budget=context.protocol_execution_budget)
        else:
            result = self.owner.runtime.run_owned(protocol, arguments["input"],
                owner_context=context, owner_binding_hash=binding_hash,
                execution_budget=context.protocol_execution_budget)
        if result.status.value == "uncertain":
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN, result.message,
                                  details={"protocol_invocation_id": result.invocation_id})
        envelope = runtime_envelope(result)
        return CapabilityHandlerResult(output=envelope,
            protocol_continuation=(self.owner.runtime.issue_continuation(result, owner_context=context)
                                   if result.status.value == "awaiting_child" else None),
            effect_receipt=ToolEffectReceipt(
            receipt_id=f"skill-runtime:{result.invocation_id}:{context.current_execution_id}",
            owner_id=SKILL_OWNER_ID, effect_identity=f"skill-runtime:{context.current_execution_id}",
            committed_at=utc_now(), result_ref=f"sequence_invocation:{result.invocation_id}",
            result_hash=canonical_json_hash(envelope)))


class ManagedSkillNodePort:
    def __init__(self, *, owner: ManagedSkillOwner,
                 binding_resolver: Callable[[ProtocolNodeDispatchRequest], OwnerBindingResolution],
                 argument_resolver: Callable[[ProtocolNodeDispatchRequest], Mapping[str, Any]]) -> None:
        self.owner, self.binding_resolver, self.argument_resolver = owner, binding_resolver, argument_resolver

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        context = request.owner_context
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None or request.protocol_invocation_id is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "skill_parent_binding_missing", "Skill requires its original executor-owned Run operation.")
        if request.pending_child_receipt is not None:
            saved = request.pending_child_receipt
            if (saved.get("receipt_type") != "managed_skill_admission"
                    or saved.get("binding") != request.node.metadata.get("owner_binding")
                    or saved.get("material_ref") != request.node.metadata.get("material_execution_ref")):
                raise ValueError("Skill continuation has a different durable admission or pin")
            admission = ManagedChildAdmission.model_validate(saved["admission"])
        else:
            resolution = self.binding_resolver(request)
            proxy = resolution.handler
            from .material_execution import MaterialExecutionBindingHandler
            if not resolution.execution_admissible or not isinstance(proxy, (OwnedToolBindingHandler, MaterialExecutionBindingHandler)):
                return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "skill_owner_unresolved", "Skill has no exact accepted execution owner.")
            handler = proxy.unwrap_owner_handler(self.owner, context)
            if not isinstance(handler, _ManagedSkillHandler):
                raise ValueError("Skill binding belongs to another handler")
            arguments = (
                {key: value for key, value in request.context.items() if not key.startswith("_")}
                if request.protocol.metadata.get("managed_tool_binding_hash") == _binding_hash(handler.definition, handler.manifest)
                else dict(self.argument_resolver(request))
            )
            identity = canonical_json_hash({"invocation": request.protocol_invocation_id, "node": request.node.node_id,
                                           "attempt": request.node_attempt, "binding": request.node.metadata["owner_binding"]})
            child_request = ManagedSkillChildRequest(
                request_id=f"skill-child:{identity}", binding_ref=handler.definition.binding.ref_id,
                version=str(handler.definition.binding.version), sha256=str(handler.definition.binding.definition_hash),
                instructions=handler.instructions, materials=handler.materials, input_value=arguments,
                input_schema=handler.input_schema, output_schema=handler.output_schema,
                parent_protocol_invocation_id=request.protocol_invocation_id, node_id=request.node.node_id,
                node_attempt=request.node_attempt)
            proxy.assert_current_binding(context)
            admission = self.owner.service.submit(child_request, owner_context=context)
        terminal = self.owner.service.terminal(admission, owner_context=context)
        if terminal is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.AWAITING_CHILD, "skill_child_admitted",
                "The actual bounded Skill child is admitted; the parent must yield before it can complete.",
                child_receipt={"receipt_type": "managed_skill_admission", "binding": request.node.metadata["owner_binding"],
                               "material_ref": request.node.metadata.get("material_execution_ref"),
                               "admission": admission.model_dump(mode="json")})
        receipt = {"receipt_type": "managed_skill_terminal", **terminal.model_dump(mode="json")}
        status = (ProtocolNodeDispatchStatus.COMPLETED if terminal.outcome == "completed" else
                  ProtocolNodeDispatchStatus.UNCERTAIN if terminal.outcome in {"uncertain", "cancelled", "timed_out"}
                  else ProtocolNodeDispatchStatus.FAILED)
        return ProtocolNodeDispatchResult(status, "skill_child_completed" if status == ProtocolNodeDispatchStatus.COMPLETED else "skill_child_failed",
            "The original Skill child returned its actual terminal receipt.", output=terminal.output, child_receipt=receipt)


def _binding_hash(definition: ToolPackageDefinition, manifest: ToolPackageManifest) -> str:
    from ..capabilities.tool_package_author import ToolPackageAuthor
    return ToolPackageAuthor.binding_hash(definition, manifest)
