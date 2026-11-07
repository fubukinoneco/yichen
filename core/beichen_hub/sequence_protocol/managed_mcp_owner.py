"""Fixed MCP binding owner shared by ordinary tools and protocol MCP nodes."""
from __future__ import annotations

import hashlib
import json
import os
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator

from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.provider import CapabilityHandlerResult, ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    OwnerBindingResolution, ToolBindingIssue, ToolBindingKind, ToolPackageDefinition, ToolPackageManifest,
)
from ..contracts import CapabilitySideEffect, ControlMode, canonical_json_hash, utc_now
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .dispatcher import ProtocolNodeDispatchStatus
from .managed_mcp_client import ManagedMcpClient, McpSessionBlocked
from .managed_mcp_contracts import (
    MAX_MCP_ARGUMENT_BYTES, MCP_OWNER_ID, MCP_SDK_VERSION, AcceptedMcpTool, bounded_json_object,
)
from .package_archive import read_owned_file
from .managed_mcp_server_runtime import ManagedMcpServerRuntime


MCP_BLOCKED = "HUB-MANAGED-MCP-BLOCKED"
MCP_FAILED = "HUB-MANAGED-MCP-FAILED"


@dataclass(frozen=True, slots=True)
class ManagedMcpExecution:
    status: ProtocolNodeDispatchStatus
    reason_code: str
    receipt: dict[str, Any]
    output: dict[str, Any] | None = None
    effect_receipt: ToolEffectReceipt | None = None


class ManagedMcpOwner:
    def __init__(
        self, *, workspace_root: Path, targets: tuple[AcceptedMcpTool, ...] = (),
        authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None,
        client: ManagedMcpClient | None = None,
        server_runtime: ManagedMcpServerRuntime | None = None,
    ) -> None:
        if not isinstance(targets, tuple) or any(not isinstance(item, AcceptedMcpTool) for item in targets):
            raise TypeError("MCP targets are finite installed owner objects, never package configuration")
        identities = [(item.ref_id, item.version) for item in targets]
        if len(identities) != len(set(identities)):
            raise ValueError("Installed MCP binding identities must be unique")
        self.targets = targets
        self.workspace_root = Path(workspace_root).resolve()
        self.authorizer = authorizer
        self.client = client or ManagedMcpClient()
        self.server_runtime = server_runtime or ManagedMcpServerRuntime()

    def resolve(
        self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        materials: Mapping[str, bytes], context: ToolExecutionContext | None,
    ) -> OwnerBindingResolution:
        del context  # Resolution is passive; real discovery belongs to explicit effect admission.
        binding = definition.binding

        def blocked(code: str, message: str, *, available: bool = True, resolved: bool = False) -> OwnerBindingResolution:
            return OwnerBindingResolution(resolved, available, False,
                issues=(ToolBindingIssue(code, binding.ref_id, message),))

        if binding.kind != ToolBindingKind.MCP:
            return blocked("mcp_binding_kind_invalid", "This owner only accepts exact MCP bindings.")
        target = next((item for item in self.targets if item.ref_id == binding.ref_id and item.version == binding.version), None)
        if target is None:
            from .managed_mcp_admission import candidate_target, restored_candidate

            try:
                candidate = candidate_target(self, definition, materials)
                if binding.definition_hash != candidate.binding_hash:
                    return blocked("mcp_binding_pin_required", f"Use the exact MCP owner binding pin {candidate.binding_hash}.")
                target = restored_candidate(self, definition, materials)
            except (ValueError, TypeError, OSError):
                target = None
        if target is None:
            return blocked("mcp_connection_binding_unresolved", "No installed connection and business owner matches this exact MCP target.")
        return self._resolve_target(target, definition, manifest, admitted=True)

    def _resolve_target(self, target: AcceptedMcpTool, definition: ToolPackageDefinition,
                        manifest: ToolPackageManifest, *, admitted: bool) -> OwnerBindingResolution:
        binding = definition.binding

        def blocked(code: str, message: str, *, available: bool = True, resolved: bool = False) -> OwnerBindingResolution:
            return OwnerBindingResolution(resolved, available, False,
                issues=(ToolBindingIssue(code, binding.ref_id, message),))

        if binding.definition_hash != target.binding_hash:
            return blocked("mcp_binding_pin_mismatch", "Use the exact connection, tool schema and business-owner pin, not a name or latest.")
        if (manifest.package_id != definition.package_id or manifest.package_version != definition.version
                or manifest.definition_hash != canonical_json_hash(definition.model_dump(mode="json"))):
            return blocked("mcp_package_definition_pin_invalid", "The package definition does not match its immutable manifest.")
        if definition.input_schema != target.input_schema or definition.output_schema != target.output_schema:
            return blocked("mcp_package_schema_mismatch", "The package contract must equal the installed MCP input and result-envelope schemas.")
        if not manifest.content_complete or manifest.missing_materials:
            return blocked("mcp_package_content_incomplete", "The declared material closure is incomplete.")
        for dependency in binding.dependencies:
            supported = (
                dependency.kind == "owner_runtime" and dependency.ref_id == MCP_OWNER_ID
                and dependency.version in {None, MCP_SDK_VERSION} and dependency.definition_hash is None
            ) or (
                dependency.kind == "external_service" and dependency.ref_id == target.connection.connection_id
                and dependency.version == target.connection.version
                and dependency.definition_hash == canonical_json_hash(target.connection.public_pin())
            )
            if not supported:
                return blocked("mcp_dependency_unverified", "The MCP owner cannot prove this exact external dependency; nothing is installed.")
        for requirement in manifest.requirements:
            if not ((requirement.kind == "owner_runtime" and requirement.requirement_id == MCP_OWNER_ID)
                    or (requirement.kind == "external_service" and requirement.requirement_id == target.connection.connection_id)):
                return blocked("mcp_requirement_unverified", "The MCP owner cannot prove this extra runtime or secret requirement.")
        if target.connection.credential_binding_required:
            return blocked("mcp_credential_adapter_unavailable", "No MCP-specific adapter to the original protected credential owner is installed.",
                           available=False, resolved=True)
        if self.authorizer is None:
            return blocked("mcp_current_authorizer_unavailable", "The original current Beichen action authorizer is required.",
                           available=False, resolved=True)
        if (issue := self.client.availability_issue()) is not None:
            return blocked(issue, "The exact installed MCP SDK is unavailable; passive import does not install it.",
                           available=False, resolved=True)
        if not admitted:
            return OwnerBindingResolution(True, True, False, effect_profile=target.effect_profile,
                issues=(ToolBindingIssue("mcp_connection_admission_required", binding.ref_id,
                                         "The declared contract still requires actual SDK discovery before execution."),))
        return OwnerBindingResolution(True, True, True, effect_profile=target.effect_profile,
                                      handler=ManagedMcpHandler(self, target))

    def admit_candidate(self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                        materials: Mapping[str, bytes], context: ToolExecutionContext,
                        admission: Callable[[dict[str, Any]], None] | None = None,
                        operation_id: str | None = None,
                        extra_authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None) -> OwnerBindingResolution:
        from .managed_mcp_admission import admit_candidate

        return admit_candidate(self, definition=definition, manifest=manifest, materials=materials, context=context,
                               admission=admission, operation_id=operation_id, extra_authorizer=extra_authorizer)

    def candidate_pin(self, *, definition: ToolPackageDefinition, materials: Mapping[str, bytes]) -> dict[str, Any]:
        from .managed_mcp_admission import candidate_target

        return candidate_target(self, definition, materials).public_pin()

    def candidate_binding_pin(self, *, definition: ToolPackageDefinition,
                              materials: Mapping[str, bytes]) -> dict[str, Any]:
        from .managed_mcp_admission import candidate_target

        target = candidate_target(self, definition, materials)
        return {"definition_hash": target.binding_hash, "owner_pin": target.public_pin()}

    def prepare_candidate_materials(self, *, materials: Mapping[str, bytes],
                                    context: ToolExecutionContext) -> tuple[dict[str, bytes], bool]:
        from .managed_mcp_material import prepare_configuration

        def before_read() -> None:
            if (not isinstance(context, ToolExecutionContext) or context.current_execution_id is None
                    or context.control_mode not in {ControlMode.WORKSPACE, ControlMode.PROJECT}
                    or self.authorizer is None):
                raise HubRuntimeError(MCP_BLOCKED, "MCP program preparation needs its original current process authority.",
                                      details={"reason_code": "mcp_current_authorizer_unavailable"})
            if context.is_cancelled() or context.begin_effect() is not None:
                raise HubRuntimeError(MCP_BLOCKED, "MCP program preparation stopped before the next declared file read.",
                                      details={"reason_code": "mcp_cancelled_at_safe_boundary"})
            reason = self.authorizer(context, "process.control")
            if reason is not None:
                raise HubRuntimeError(MCP_BLOCKED, "The original current action policy denied MCP program preparation.",
                                      details={"reason_code": reason})

        return prepare_configuration(materials, before_read=before_read)

    def candidate_admission_receipt(self, *, definition: ToolPackageDefinition,
                                    materials: Mapping[str, bytes]) -> dict[str, Any]:
        from .managed_mcp_admission import restored_candidate

        target = restored_candidate(self, definition, materials)
        assert target.connection.cwd is not None
        return json.loads(read_owned_file(target.connection.cwd / "admission_receipt.json", max_bytes=256 * 1024))

    def _authorize(self, target: AcceptedMcpTool, context: ToolExecutionContext,
                   extra_authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None) -> None:
        if (not isinstance(context, ToolExecutionContext) or context.current_execution_id is None
                or context.control_mode not in target.effect_profile.allowed_control_modes):
            raise McpSessionBlocked("mcp_original_execution_context_missing")
        if context.is_cancelled() or context.begin_effect() is not None:
            raise McpSessionBlocked("mcp_cancelled_at_safe_boundary")
        actions = (["process.control"] if target.connection.transport == "stdio" else [])
        if target.business_effect_profile.canonical_action_ref is not None:
            actions.append(target.business_effect_profile.canonical_action_ref)
        for action in dict.fromkeys(actions):
            authorizers = (self.authorizer,) if self.authorizer is extra_authorizer else (self.authorizer, extra_authorizer)
            for authorizer in authorizers:
                if authorizer is not None and (reason := authorizer(context, action)) is not None:
                    raise McpSessionBlocked(reason)
        if self.authorizer is None:
            raise McpSessionBlocked("mcp_current_authorizer_unavailable")
        self.server_runtime.assert_available(target.connection, context)

    def execute(
        self, target: AcceptedMcpTool, arguments: dict[str, Any], context: ToolExecutionContext, *,
        operation_id: str, cancellation_check: Callable[[], bool] | None = None,
        launch_guard: Callable[[], None] | None = None,
        admission: Callable[[dict[str, Any]], None] | None = None,
        extra_authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None,
        lineage: Mapping[str, Any] | None = None,
    ) -> ManagedMcpExecution:
        receipt = {**dict(lineage or {}), "receipt_type": "sequence_managed_mcp_operation", "operation_id": operation_id,
                   "parent_operation_id": str(getattr(context, "current_execution_id", None)), "pin": target.public_pin(),
                   "status": "not_started", "effect_status": "not_started"}
        observed = receipt
        try:
            self._authorize(target, context, extra_authorizer)
            arguments = bounded_json_object(arguments, MAX_MCP_ARGUMENT_BYTES)
            if next(Draft202012Validator(target.input_schema).iter_errors(arguments), None) is not None:
                raise McpSessionBlocked("mcp_input_schema_invalid")
            directory = self._operation_directory(operation_id)
            if (directory / "admission.json").exists():
                return self._replay_result(receipt, directory)
        except McpSessionBlocked as exc:
            return ManagedMcpExecution(ProtocolNodeDispatchStatus.BLOCKED, exc.reason_code, receipt)
        except (ValueError, TypeError, OSError):
            return ManagedMcpExecution(ProtocolNodeDispatchStatus.FAILED, "mcp_request_invalid", receipt)
        cancelled = context.is_cancelled if cancellation_check is None else (
            lambda: context.is_cancelled() or cancellation_check()
        )

        def current() -> None:
            if launch_guard is not None:
                try:
                    launch_guard()
                except Exception as exc:
                    raise McpSessionBlocked("mcp_accepted_binding_changed") from exc
            self._authorize(target, context, extra_authorizer)

        def before_connect() -> None:
            current()
            directory.mkdir(parents=True, exist_ok=True)
            marker = {**receipt, "status": "started", "effect_status": "connection_pending"}
            try:
                self._write_immutable(directory / "admission.json", marker)
                if admission is not None:
                    admission(marker)
            except Exception as exc:
                raise McpSessionBlocked("mcp_admission_not_recorded") from exc

        try:
            outcome = self.client.call(target, arguments, cancellation_check=cancelled,
                                       before_connect=before_connect, before_call=current)
            observed = {**receipt, "mcp_receipt": outcome.receipt}
            business_effectful = (target.result_scope == "original_owner_commit" and
                target.business_effect_profile.side_effect not in {CapabilitySideEffect.NONE, CapabilitySideEffect.READ})
            effect_receipt = None
            if business_effectful and outcome.call_started and target.effect_receipt_reader is not None:
                effect_receipt = target.effect_receipt_reader(outcome.receipt, operation_id)
                if effect_receipt is not None and not isinstance(effect_receipt, ToolEffectReceipt):
                    raise ValueError("The original MCP business owner returned an invalid receipt")
            output = _result_envelope(outcome.result) if outcome.result is not None else None
            valid_output = output is not None and next(Draft202012Validator(target.output_schema).iter_errors(output), None) is None
            if (outcome.reason_code == "mcp_call_returned" and valid_output
                    and (not business_effectful or effect_receipt is not None)):
                final = ManagedMcpExecution(ProtocolNodeDispatchStatus.COMPLETED, "mcp_operation_completed",
                    {**observed, "status": "succeeded", "effect_status": "owner_receipt_confirmed" if business_effectful
                     else "mcp_call_returned" if target.result_scope == "mcp_call" else "query_completed",
                     "business_effect_receipt": effect_receipt.model_dump(mode="json") if effect_receipt else None},
                    output, effect_receipt)
            else:
                started_transport = bool(outcome.receipt.get("transport", {}).get("opened"))
                unknown = business_effectful and outcome.call_started or target.connection.transport == "stdio" and started_transport
                final = ManagedMcpExecution(ProtocolNodeDispatchStatus.UNCERTAIN if unknown else ProtocolNodeDispatchStatus.FAILED,
                    "mcp_effect_receipt_unavailable" if business_effectful and outcome.reason_code == "mcp_call_returned"
                    else "mcp_output_schema_invalid" if outcome.reason_code == "mcp_call_returned" and not valid_output
                    else outcome.reason_code,
                    {**observed, "status": "effect_unknown" if unknown else "failed",
                     "effect_status": "unknown" if unknown else "not_committed"})
            result_ref, result_hash = self._persist_receipt(operation_id, final.receipt)
            if (final.status == ProtocolNodeDispatchStatus.COMPLETED and target.connection.transport == "stdio"
                    and not business_effectful):
                final = ManagedMcpExecution(final.status, final.reason_code, final.receipt, final.output, ToolEffectReceipt(
                    receipt_id=operation_id, owner_id=MCP_OWNER_ID, effect_identity=f"mcp_transport:{operation_id}",
                    committed_at=utc_now(), result_ref=result_ref, result_hash=result_hash,
                ))
            return final
        except Exception as exc:
            return ManagedMcpExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "mcp_owner_result_unconfirmed",
                {**observed, "status": "effect_unknown", "effect_status": "unknown", "exception_type": type(exc).__name__})

    def _operation_directory(self, operation_id: str) -> Path:
        if re.fullmatch(r"mcpop_[0-9a-f]{32}", operation_id) is None:
            raise ValueError("MCP operations require an original runtime identity")
        return self.workspace_root / operation_id

    @staticmethod
    def _write_immutable(path: Path, payload: Mapping[str, Any]) -> str:
        data = json.dumps(dict(payload), ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        with path.open("xb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        return hashlib.sha256(data).hexdigest()

    def _persist_receipt(self, operation_id: str, receipt: Mapping[str, Any]) -> tuple[str, str]:
        directory = self._operation_directory(operation_id)
        directory.mkdir(parents=True, exist_ok=True)
        return f"managed_mcp_operation:{operation_id}", self._write_immutable(directory / "receipt.json", receipt)

    def read_operation_receipt(self, result_ref: str, *, expected_hash: str) -> dict[str, Any]:
        prefix = "managed_mcp_operation:"
        if not result_ref.startswith(prefix):
            raise ValueError("Invalid original MCP receipt reference")
        data = read_owned_file(self._operation_directory(result_ref[len(prefix):]) / "receipt.json", max_bytes=512 * 1024)
        if hashlib.sha256(data).hexdigest() != expected_hash:
            raise ValueError("MCP operation evidence differs from its immutable receipt")
        return json.loads(data)

    def _replay_result(self, receipt: dict[str, Any], directory: Path) -> ManagedMcpExecution:
        previous = None
        try:
            previous = json.loads(read_owned_file(directory / "receipt.json", max_bytes=512 * 1024))
        except (OSError, ValueError):
            pass
        return ManagedMcpExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "mcp_operation_replay_forbidden",
            {**receipt, "status": "effect_unknown", "effect_status": "unknown", "prior_receipt": previous,
             "automatic_replay": False})


@dataclass(frozen=True, slots=True)
class ManagedMcpHandler:
    owner: ManagedMcpOwner
    target: AcceptedMcpTool

    def managed_pin(self) -> dict[str, Any]:
        return self.target.public_pin()

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
            raise HubRuntimeError(MCP_BLOCKED, "The MCP call has no original executor operation binding.")
        operation_id = mcp_operation_id(str(context.current_execution_id), self.target.binding_hash)
        result = self.owner.execute(self.target, arguments, context, operation_id=operation_id)
        if result.status != ProtocolNodeDispatchStatus.COMPLETED:
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN if result.status == ProtocolNodeDispatchStatus.UNCERTAIN
                else MCP_BLOCKED if result.status == ProtocolNodeDispatchStatus.BLOCKED else MCP_FAILED,
                "The exact MCP owner did not confirm this operation.",
                details={"reason_code": result.reason_code, "mcp_receipt": result.receipt})
        return CapabilityHandlerResult(output=result.output, effect_receipt=result.effect_receipt)


def mcp_operation_id(*parts: str) -> str:
    return "mcpop_" + hashlib.sha256("\0".join(parts).encode("utf-8")).hexdigest()[:32]


def _result_envelope(raw: Mapping[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in raw.items() if key in {"content", "structuredContent", "isError", "_meta"}}
