from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.provider import CapabilityHandlerResult, ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    OwnerBindingResolution, OwnerEffectProfile, ToolBindingIssue, ToolBindingKind,
    ToolPackageDefinition, ToolPackageManifest,
)
from ..contracts import CapabilityAccessProfile, CapabilitySideEffect, canonical_json_hash, utc_now
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus
from .managed_async_contract import business_contract, runtime_envelope
from .protocol_pin import ProtocolVersionPin
from .registry import AbilityProtocolRegistry
from .runtime import ProtocolRuntime


PROTOCOL_OWNER_ID = "beichen.sequence_protocol"


class ManagedProtocolOwner:
    def __init__(self, *, registry: AbilityProtocolRegistry, runtime: ProtocolRuntime) -> None:
        self.registry, self.runtime = registry, runtime
        self.effect_profile = OwnerEffectProfile(side_effect=CapabilitySideEffect.EXTERNAL,
            access_profile=CapabilityAccessProfile.EFFECTFUL, timeout_seconds=195.0)

    def node_contract(self, pin: ProtocolVersionPin) -> tuple[dict[str, Any], dict[str, Any]]:
        protocol = self.registry.get_exact(pin)
        return protocol.metadata.get("input_schema", {"type": "object"}), protocol.metadata.get("output_schema", {"type": "object"})

    def accepted_contract(self, definition: ToolPackageDefinition) -> tuple[dict[str, Any], dict[str, Any]]:
        binding = definition.binding
        if binding.kind != ToolBindingKind.PROTOCOL or binding.definition_hash is None:
            raise ValueError("An accepted protocol business contract requires its exact content pin")
        protocol = self.registry.read_accepted(ProtocolVersionPin(ref_id=binding.ref_id,
            version=str(binding.version), definition_hash=binding.definition_hash))
        actual = protocol.metadata.get("input_schema", {"type": "object"}), protocol.metadata.get("output_schema", {"type": "object"})
        if business_contract(definition.input_schema, definition.output_schema) != actual:
            raise ValueError("The immutable async envelope differs from its accepted business schemas")
        return actual

    def resolve(self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                materials: Mapping[str, bytes], context: ToolExecutionContext | None) -> OwnerBindingResolution:
        return self._resolve(definition=definition, manifest=manifest, materials=materials,
                             context=context, resume_invocation_id=None)

    def resolve_resume(self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                       materials: Mapping[str, bytes], context: ToolExecutionContext,
                       resume_invocation_id: str) -> OwnerBindingResolution:
        return self._resolve(definition=definition, manifest=manifest, materials=materials,
                             context=context, resume_invocation_id=resume_invocation_id)

    def _resolve(self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                 materials: Mapping[str, bytes], context: ToolExecutionContext | None,
                 resume_invocation_id: str | None) -> OwnerBindingResolution:
        del materials
        binding = definition.binding
        if binding.kind != ToolBindingKind.PROTOCOL or binding.definition_hash is None:
            return OwnerBindingResolution(False, True, False, issues=(ToolBindingIssue(
                "protocol_exact_pin_required", binding.ref_id, "A protocol binding needs an exact accepted version and content pin."),))
        pin = ProtocolVersionPin(ref_id=binding.ref_id, version=str(binding.version), definition_hash=binding.definition_hash)
        try:
            declared = business_contract(definition.input_schema, definition.output_schema)
            if resume_invocation_id is None:
                actual = self.node_contract(pin)
            else:
                protocol = self.runtime.resume_definition(resume_invocation_id, owner_context=context, pin=pin)
                actual = protocol.metadata.get("input_schema", {"type": "object"}), protocol.metadata.get("output_schema", {"type": "object"})
            if declared != actual:
                raise ValueError("the async envelope does not expose the pinned protocol business schemas")
        except Exception:
            return OwnerBindingResolution(False, True, False, issues=(ToolBindingIssue(
                "protocol_pin_or_async_contract_unavailable", binding.ref_id,
                "The exact registered protocol content or its explicit async run/resume contract is unavailable."),))
        issues: list[ToolBindingIssue] = []
        for dependency in binding.dependencies:
            if dependency.kind == "owner_runtime" and dependency.ref_id == PROTOCOL_OWNER_ID and dependency.version in {None, "v1"} and dependency.definition_hash is None:
                continue
            if dependency.kind == "protocol" and dependency.version is not None and dependency.definition_hash is not None:
                try:
                    read = self.registry.get_exact if resume_invocation_id is None else self.registry.read_accepted
                    read(ProtocolVersionPin(ref_id=dependency.ref_id, version=dependency.version, definition_hash=dependency.definition_hash))
                    continue
                except Exception:
                    pass
            issues.append(ToolBindingIssue("protocol_dependency_unresolved", dependency.ref_id,
                "The installed protocol owner cannot verify this declared exact dependency."))
        for requirement in manifest.requirements:
            if requirement.kind != "owner_runtime" or requirement.requirement_id != PROTOCOL_OWNER_ID:
                issues.append(ToolBindingIssue("protocol_requirement_unresolved", requirement.requirement_id,
                    "The declared external requirement is not proven by the existing protocol owner."))
        if issues:
            return OwnerBindingResolution(False, True, False, issues=tuple(issues))
        return OwnerBindingResolution(True, True, True, effect_profile=self.effect_profile,
                                      handler=_ManagedProtocolHandler(self, pin))


@dataclass(frozen=True, slots=True)
class _ManagedProtocolHandler:
    owner: ManagedProtocolOwner
    pin: ProtocolVersionPin

    def node_contract(self) -> tuple[dict[str, Any], dict[str, Any]]:
        return self.owner.node_contract(self.pin)

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        if "resume_invocation_id" in arguments:
            saved = self.owner.runtime.invocation_journal.checkpoint(arguments["resume_invocation_id"])
            if saved["protocol_pin"] != self.pin.model_dump(mode="json"):
                raise ValueError("the requested continuation belongs to another exact protocol binding")
            result = self.owner.runtime.resume(arguments["resume_invocation_id"], owner_context=context,
                                               cancellation_check=context.is_cancelled,
                                               execution_budget=context.protocol_execution_budget)
        else:
            result = self.owner.runtime.run(self.pin.ref_id, arguments["input"], exact_pin=self.pin,
                                            owner_context=context, cancellation_check=context.is_cancelled,
                                            execution_budget=context.protocol_execution_budget)
        if result.status.value == "uncertain":
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN, result.message,
                                  details={"protocol_invocation_id": result.invocation_id})
        envelope = runtime_envelope(result)
        payload = {**envelope, "_response_attachments": [item.model_dump(mode="json") for item in result.response_attachments]} if result.response_attachments else envelope
        return CapabilityHandlerResult(output=payload,
            protocol_continuation=(self.owner.runtime.issue_continuation(result, owner_context=context)
                                   if result.status.value == "awaiting_child" else None),
            effect_receipt=ToolEffectReceipt(receipt_id=f"protocol-runtime:{result.invocation_id}:{context.current_execution_id}",
                owner_id=PROTOCOL_OWNER_ID, effect_identity=f"protocol-runtime:{context.current_execution_id}",
                committed_at=utc_now(), result_ref=f"sequence_invocation:{result.invocation_id}", result_hash=canonical_json_hash(envelope)))


class ManagedProtocolNodePort:
    def __init__(self, *, owner: ManagedProtocolOwner,
                 argument_resolver: Callable[[ProtocolNodeDispatchRequest], Mapping[str, Any]]) -> None:
        self.owner, self.argument_resolver = owner, argument_resolver

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        binding = request.node.metadata.get("owner_binding", {})
        if binding.get("kind") != "protocol":
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "protocol_exact_pin_missing", "The child protocol has no exact accepted content pin.")
        pin = ProtocolVersionPin(ref_id=binding["ref_id"], version=binding["version"], definition_hash=binding["definition_hash"])
        if request.owner_context is None or request.protocol_invocation_id is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "protocol_parent_binding_missing", "The child protocol has no original caller operation.")
        identity = canonical_json_hash({"parent": request.protocol_invocation_id, "node": request.node.node_id,
                                       "attempt": request.node_attempt, "pin": pin.model_dump(mode="json")})
        child_invocation = f"inv_{identity[:32]}"
        if request.pending_child_receipt is not None:
            receipt = request.pending_child_receipt
            if (receipt.get("receipt_type") != "managed_protocol_invocation"
                    or receipt.get("protocol_invocation_id") != child_invocation
                    or receipt.get("pin") != pin.model_dump(mode="json")):
                raise ValueError("the child protocol continuation does not match its original pin and lineage")
            self.owner.runtime.resume_definition(child_invocation, owner_context=request.owner_context, pin=pin)
            result = self.owner.runtime.resume(child_invocation, owner_context=request.owner_context,
                cancellation_check=request.cancellation_check, execution_budget=request.execution_budget,
                _monitoring_parent=request.protocol_invocation_id)
        else:
            self.owner.registry.get_exact(pin)
            result = self.owner.runtime.run(pin.ref_id, dict(self.argument_resolver(request)), exact_pin=pin,
                owner_context=request.owner_context, cancellation_check=request.cancellation_check,
                protocol_invocation_id=child_invocation, execution_budget=request.execution_budget,
                _monitoring_parent=request.protocol_invocation_id)
        receipt = {"receipt_type": "managed_protocol_invocation", "protocol_invocation_id": child_invocation,
                   "pin": pin.model_dump(mode="json"), "status": result.status.value,
                   "node_receipts": result.node_receipts}
        return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus(result.status.value), result.reason_code,
                                          result.message, output=result.output, child_receipt=receipt)
