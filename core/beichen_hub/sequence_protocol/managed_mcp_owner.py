"""Fixed MCP binding owner shared by ordinary tools and protocol MCP nodes."""
from __future__ import annotations

import hashlib
import json
import os
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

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

if TYPE_CHECKING:
    from .monitoring_owner import SequenceProtocolMonitor


MCP_BLOCKED = "HUB-MANAGED-MCP-BLOCKED"
MCP_FAILED = "HUB-MANAGED-MCP-FAILED"


@dataclass(frozen=True, slots=True)
class ManagedMcpExecution:
    status: ProtocolNodeDispatchStatus
    reason_code: str
    receipt: dict[str, Any]
    output: dict[str, Any] | None = None
    effect_receipt: ToolEffectReceipt | None = None
    result_ref: str | None = None
    result_hash: str | None = None


class ManagedMcpOwner:
    def __init__(
        self, *, workspace_root: Path, targets: tuple[AcceptedMcpTool, ...] = (),
        authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None,
        client: ManagedMcpClient | None = None,
        server_runtime: ManagedMcpServerRuntime | None = None,
        monitoring: SequenceProtocolMonitor | None = None,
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
        self.monitoring = monitoring
        if monitoring is not None:
            monitoring.wire_original_recovery('mcp', self._read_monitoring_terminal)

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
            from .managed_mcp_admission import candidate_target, restored_candidate_admission

            try:
                candidate = candidate_target(self, definition, materials)
                if binding.definition_hash != candidate.binding_hash:
                    return blocked("mcp_binding_pin_required", f"Use the exact MCP owner binding pin {candidate.binding_hash}.")
                target, _ = restored_candidate_admission(self, definition, materials)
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
                        extra_authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None,
                        rediscover_stale_binding: bool = False) -> OwnerBindingResolution:
        from .managed_mcp_admission import admit_candidate

        return admit_candidate(self, definition=definition, manifest=manifest, materials=materials, context=context,
                               admission=admission, operation_id=operation_id, extra_authorizer=extra_authorizer,
                               rediscover_stale_binding=rediscover_stale_binding)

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
        from .managed_mcp_admission import restored_candidate_admission

        _, receipt = restored_candidate_admission(self, definition, materials)
        return receipt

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
        owned_registration: tuple[str, str, int] | None = None,
    ) -> ManagedMcpExecution:
        def initial() -> None:
            self._authorize(target, context, extra_authorizer)

        def current() -> None:
            if launch_guard is not None:
                try:
                    launch_guard()
                except Exception as exc:
                    raise McpSessionBlocked("mcp_accepted_binding_changed") from exc
            initial()

        def cancelled() -> bool:
            return context.is_cancelled() or (cancellation_check is not None and cancellation_check())

        return self._run_operation(target, arguments, operation_id=operation_id,
            parent_operation_id=str(getattr(context, "current_execution_id", None)),
            initial=initial, connect=current, call=current, cancelled=cancelled,
            admission=admission, lineage=lineage, owned_registration=owned_registration)

    def _run_operation(
        self, target: AcceptedMcpTool, arguments: dict[str, Any], *, operation_id: str,
        parent_operation_id: str, initial: Callable[[], None], connect: Callable[[], None],
        call: Callable[[], None], cancelled: Callable[[], bool],
        admission: Callable[[dict[str, Any]], None] | None = None,
        lineage: Mapping[str, Any] | None = None,
        owned_registration: tuple[str, str, int] | None = None,
    ) -> ManagedMcpExecution:
        # Private physical runner. Keep authority, arguments and result/unknown
        # ownership on the two original owner entry paths; never expose these
        # callbacks as a permission interface.
        receipt = {**dict(lineage or {}), "receipt_type": "sequence_managed_mcp_operation", "operation_id": operation_id,
                   "parent_operation_id": parent_operation_id, "pin": target.public_pin(),
                   "status": "not_started", "effect_status": "not_started"}
        observed = receipt
        admitted_to_monitor = False
        try:
            initial()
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
        def before_connect() -> None:
            nonlocal admitted_to_monitor
            connect()
            directory.mkdir(parents=True, exist_ok=True)
            marker = {**receipt, "status": "started", "effect_status": "connection_pending"}
            try:
                self._write_immutable(directory / "admission.json", marker)
                if admission is not None:
                    admission(marker)
            except Exception as exc:
                raise McpSessionBlocked("mcp_admission_not_recorded") from exc
            admitted_to_monitor = self._observe_admitted(target, marker, owned_registration)

        try:
            outcome = self.client.call(target, arguments, cancellation_check=cancelled,
                                       before_connect=before_connect, before_call=call)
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
            if admitted_to_monitor:
                self._observe_terminal(operation_id, final.receipt)
            if (final.status == ProtocolNodeDispatchStatus.COMPLETED and target.connection.transport == "stdio"
                    and not business_effectful):
                final = ManagedMcpExecution(final.status, final.reason_code, final.receipt, final.output, ToolEffectReceipt(
                    receipt_id=operation_id, owner_id=MCP_OWNER_ID, effect_identity=f"mcp_transport:{operation_id}",
                    committed_at=utc_now(), result_ref=result_ref, result_hash=result_hash,
                ))
            return ManagedMcpExecution(final.status, final.reason_code, final.receipt, final.output,
                final.effect_receipt, result_ref, result_hash)
        except Exception as exc:
            if admitted_to_monitor:
                self._observe_terminal(operation_id, {})
            return ManagedMcpExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "mcp_owner_result_unconfirmed",
                {**observed, "status": "effect_unknown", "effect_status": "unknown", "exception_type": type(exc).__name__})

    def _observe_admitted(self, target, marker, registration) -> bool:
        monitor = self.monitoring
        if monitor is None:
            return False
        try:
            from .monitoring_owner import owned_monitoring_resource

            identifier, digest, revision = registration if registration is not None else (
                target.ref_id, target.binding_hash, None)
            origin = 'workbench' if marker.get('origin_harness') == 'workbench' else 'beichen'
            monitor.observe_resource_admission(resource=owned_monitoring_resource('mcp', identifier),
                version_sha256=digest, version_revision=revision, invocation_id=marker['operation_id'],
                execution_harness=origin, origin_harness=origin)
            return True
        except Exception:
            monitor._mark_gap()
            return False

    @staticmethod
    def _monitoring_outcome(receipt):
        status = receipt.get('status')
        reason = receipt.get('mcp_receipt', {}).get('reason_code')
        if status == 'succeeded':
            return 'succeeded'
        if status != 'failed':
            return 'unknown'
        if reason in {'mcp_cancelled', 'mcp_cancelled_before_call', 'mcp_cancelled_before_connect'}:
            return 'cancelled'
        if reason in {'mcp_shared_target_revoked', 'mcp_workbench_authority_denied', 'mcp_accepted_binding_changed'}:
            return 'denied'
        return 'failed'

    def _observe_terminal(self, operation_id, receipt) -> None:
        try:
            from .monitoring import AttemptError, AttemptFact, MonitoringLink

            outcome = self._monitoring_outcome(receipt)
            observed = receipt.get('mcp_receipt', {})
            attempts = ()
            if observed.get('call_started') is True or observed.get('transport', {}).get('opened') is True:
                errors = ()
                reason_code = observed.get('reason_code')
                if outcome in {'failed', 'unknown'} and type(reason_code) is str and re.fullmatch(r'mcp_[a-z_]{1,59}', reason_code):
                    errors = (AttemptError(error_id=operation_id, code=reason_code.upper()),)
                elapsed = observed.get('duration_seconds')
                attempts = (AttemptFact(attempt_id=operation_id, outcome=outcome, errors=errors,
                    elapsed_ms=int(elapsed * 1000) if type(elapsed) in {int, float} and 0 <= elapsed <= 190 else None),)
            parent = receipt.get('protocol_invocation_id')
            link = MonitoringLink(parent_invocation_id=parent, relation='nested') if parent is not None else None
            self.monitoring.observe_resource_terminal(operation_id, outcome=outcome, attempts=attempts, link=link)
        except Exception:
            self.monitoring._mark_gap()

    def _read_monitoring_terminal(self, operation_id: str):
        try:
            directory = self._operation_directory(operation_id)
            marker = json.loads(read_owned_file(directory / 'admission.json', max_bytes=512 * 1024))
            receipt = json.loads(read_owned_file(directory / 'receipt.json', max_bytes=512 * 1024))
            if (marker.get('status') != 'started' or marker.get('operation_id') != operation_id
                    or marker.get('receipt_type') != 'sequence_managed_mcp_operation'
                    or any(receipt.get(key) != value for key, value in marker.items() if key not in {'status', 'effect_status'})):
                return None
            return self._monitoring_outcome(receipt)
        except (OSError, ValueError, TypeError, AttributeError):
            return None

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

    def _read_delegated_outcome(self, operation_id: str, *, settlement_sha256: str) -> ManagedMcpExecution | None:
        """Read the exact original marker and terminal receipt. Never launch or repair either."""
        directory = self._operation_directory(operation_id)
        try:
            marker = json.loads(read_owned_file(directory / "admission.json", max_bytes=512 * 1024))
            if (type(marker) is not dict or marker.get("operation_id") != operation_id
                    or marker.get("settlement_sha256") != settlement_sha256
                    or marker.get("receipt_type") != "sequence_managed_mcp_operation"
                    or marker.get("status") != "started" or marker.get("effect_status") != "connection_pending"):
                return None
            data = read_owned_file(directory / "receipt.json", max_bytes=512 * 1024)
            receipt = json.loads(data)
            if (type(receipt) is not dict or any(receipt.get(key) != value for key, value in marker.items()
                    if key not in {"status", "effect_status"})):
                return None
            observed = receipt.get("mcp_receipt")
            if (type(observed) is not dict or observed.get("pin") != marker.get("pin")
                    or observed.get("automatic_replay") is not False
                    or type(observed.get("call_started")) is not bool or type(observed.get("transport")) is not dict):
                return None
            output = None
            if receipt.get("status") == "succeeded" and observed.get("reason_code") == "mcp_call_returned":
                pin = marker["pin"]
                if type(pin) is not dict or pin.get("result_scope") not in {"mcp_call", "original_owner_commit"}:
                    return None
                business_effectful = (pin["result_scope"] == "original_owner_commit"
                    and CapabilitySideEffect(pin["business_side_effect"]) not in {CapabilitySideEffect.NONE, CapabilitySideEffect.READ})
                if business_effectful:
                    if (receipt.get("effect_status") != "owner_receipt_confirmed"
                            or type(receipt.get("business_effect_receipt")) is not dict):
                        return None
                    ToolEffectReceipt.model_validate(receipt["business_effect_receipt"])
                elif (receipt.get("effect_status") != ("mcp_call_returned" if pin["result_scope"] == "mcp_call" else "query_completed")
                      or receipt.get("business_effect_receipt") is not None):
                    return None
                raw = observed.get("raw_result")
                if (type(raw) is not dict or observed.get("call_started") is not True
                        or observed.get("result_hash") != canonical_json_hash(raw)):
                    return None
                status, output = ProtocolNodeDispatchStatus.COMPLETED, _result_envelope(raw)
            elif receipt.get("status") == "failed" and receipt.get("effect_status") == "not_committed":
                status = ProtocolNodeDispatchStatus.FAILED
            else:
                return None
            return ManagedMcpExecution(status, "mcp_original_receipt_observed", receipt, output,
                result_ref=f"managed_mcp_operation:{operation_id}", result_hash=hashlib.sha256(data).hexdigest())
        except (OSError, ValueError, TypeError, AttributeError, KeyError):
            return None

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
    owned_registration: tuple[str, str, int] | None = None

    def managed_pin(self) -> dict[str, Any]:
        return self.target.public_pin()

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
            raise HubRuntimeError(MCP_BLOCKED, "The MCP call has no original executor operation binding.")
        operation_id = mcp_operation_id(str(context.current_execution_id), self.target.binding_hash)
        result = self.owner.execute(self.target, arguments, context, operation_id=operation_id,
                                    owned_registration=self.owned_registration)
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
