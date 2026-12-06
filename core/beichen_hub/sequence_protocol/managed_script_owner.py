"""One fixed dynamic-code owner shared by authored tools and SCRIPT nodes."""
from __future__ import annotations

import hashlib
import json
import os
import stat
import sys
import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator

from ..capabilities.engineering.process import ControlledProcessRunner, ProcessResult
from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.provider import CapabilityHandlerResult, ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    OwnerBindingResolution, OwnerEffectProfile, ToolBindingIssue, ToolBindingKind,
    ToolPackageDefinition, ToolPackageManifest,
)
from ..contracts import (
    CapabilityAccessProfile, CapabilityFailurePolicy, CapabilitySideEffect,
    canonical_json_hash, utc_now,
)
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .dispatcher import (
    ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus,
)
from .invocation_journal import ProtocolInvocationJournal
from .managed_script_binding import ManagedScriptMaterial
from .managed_script_worker import (
    MAX_ARGUMENT_BYTES, MAX_INPUT_BYTES, RUNTIME_OWNER_ID, RUNTIME_PROFILE,
    SCRIPT_WORKER_SWITCH, WINDOWS_OPERATION_SWITCH, WORKER_PROTOCOL, _json_object,
    script_execution_pin, windows_operation_pin,
)
from .package_archive import read_owned_file


SCRIPT_INVALID = "HUB-MANAGED-SCRIPT-INVALID"
SCRIPT_BLOCKED = "HUB-MANAGED-SCRIPT-BLOCKED"
MAX_SCRIPT_RECEIPT_BYTES = 128 * 1024
SCRIPT_RECEIPT_RESULT_RESERVE_BYTES = 4 * 1024


@dataclass(frozen=True, slots=True)
class ManagedScriptExecution:
    status: ProtocolNodeDispatchStatus
    reason_code: str
    receipt: dict[str, Any]
    output: dict[str, Any] | None = None


class ManagedScriptOwner:
    def __init__(
        self, *, runner: ControlledProcessRunner, workspace_root: Path,
        command: tuple[str, ...] | None = None, timeout_seconds: float = 30.0,
    ) -> None:
        if not 0 < timeout_seconds <= 180:
            raise ValueError("Managed SCRIPT timeout exceeds the fixed owner bounds")
        self.runner = runner
        self.workspace_root = Path(workspace_root).resolve()
        self.command = command if command is not None else (
            (sys.executable, SCRIPT_WORKER_SWITCH) if getattr(sys, "frozen", False) else None
        )
        self.timeout_seconds = timeout_seconds
        self._inventory: dict[str, Any] | None = None
        self._inventory_error: str | None = None
        self._inventory_lock = threading.Lock()
        self.effect_profile = OwnerEffectProfile(
            side_effect=CapabilitySideEffect.PROCESS, canonical_action_ref="process.control",
            access_profile=CapabilityAccessProfile.EFFECTFUL,
            failure_policy=CapabilityFailurePolicy.STOP, timeout_seconds=timeout_seconds + 6.0,
        )

    @staticmethod
    def _environment(cwd: Path) -> dict[str, str]:
        environment = {"TEMP": str(cwd), "TMP": str(cwd), "PATH": ""}
        if os.name == "nt":
            for key in ("SYSTEMROOT", "WINDIR"):
                value = os.environ.get(key)
                if value is not None:
                    environment[key] = value
        return environment

    def _runtime_inventory(self) -> dict[str, Any] | None:
        with self._inventory_lock:
            if self._inventory is not None or self._inventory_error is not None:
                return self._inventory
            if not self.command:
                self._inventory_error = "script_packaged_runtime_unavailable"
                return None
            try:
                cwd = Path(self.command[0]).resolve().parent
                result = self.runner.run(
                    [*self.command, "--inventory"], cwd=cwd,
                    timeout_seconds=10.0, output_limit_bytes=64 * 1024,
                    cancellation_check=lambda: False, environment=self._environment(cwd),
                    environment_mode="replace", input_bytes=b"",
                )
                inventory = json.loads(result.stdout)
                if (result.outcome != "completed" or result.exit_code != 0
                        or not isinstance(inventory, dict)
                        or inventory.get("protocol") != WORKER_PROTOCOL
                        or inventory.get("runtime_profile") != RUNTIME_PROFILE
                        or inventory.get("owner_id") != RUNTIME_OWNER_ID
                        or inventory.get("deployment") not in {"packaged", "source_test_only"}
                        or not isinstance(inventory.get("modules"), dict)):
                    raise ValueError("Fixed worker returned no valid runtime inventory")
                self._inventory = inventory
            except (HubRuntimeError, ValueError, OSError):
                self._inventory_error = "script_runtime_inventory_unavailable"
            return self._inventory

    @staticmethod
    def _receipt_bytes(receipt: Mapping[str, Any], *, reserve_bytes: int = 0) -> bytes:
        data = json.dumps(dict(receipt), ensure_ascii=False, allow_nan=False,
                          separators=(",", ":"), sort_keys=True).encode("utf-8")
        if len(data) + reserve_bytes > MAX_SCRIPT_RECEIPT_BYTES:
            raise ValueError("The declared SCRIPT pin/operation receipt exceeds its byte budget")
        return data

    def _persist_operation_receipt(self, receipt: Mapping[str, Any]) -> tuple[str, str]:
        operation_id = str(receipt["operation_id"])
        path = self._receipt_path(f"managed_script_operation:{operation_id}")
        data = self._receipt_bytes(receipt)
        for parent in path.parents:
            info = parent.lstat()
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("Linked SCRIPT receipt directories are not owner evidence")
        if path.exists():
            if read_owned_file(path, max_bytes=MAX_SCRIPT_RECEIPT_BYTES) != data:
                raise ValueError("An immutable SCRIPT operation receipt already differs")
        else:
            with path.open("xb") as stream:
                stream.write(data)
                stream.flush()
                os.fsync(stream.fileno())
            if read_owned_file(path, max_bytes=MAX_SCRIPT_RECEIPT_BYTES) != data:
                raise ValueError("The SCRIPT receipt changed during persistence")
        return f"managed_script_operation:{operation_id}", hashlib.sha256(data).hexdigest()

    def _receipt_path(self, result_ref: str) -> Path:
        prefix = "managed_script_operation:seqop_"
        if (not result_ref.startswith(prefix) or len(result_ref[len(prefix):]) != 32
                or any(c not in "0123456789abcdef" for c in result_ref[len(prefix):])):
            raise ValueError("Managed SCRIPT receipts require an exact owner operation reference")
        return self.workspace_root / result_ref.partition(":")[2] / "process_receipt.json"

    def read_operation_receipt(self, result_ref: str, *, expected_hash: str) -> dict[str, Any]:
        data = read_owned_file(self._receipt_path(result_ref), max_bytes=MAX_SCRIPT_RECEIPT_BYTES)
        if hashlib.sha256(data).hexdigest() != expected_hash:
            raise ValueError("Managed SCRIPT operation evidence differs from its effect receipt")
        result = json.loads(data)
        if not isinstance(result, dict) or result.get("operation_id") != result_ref.partition(":")[2]:
            raise ValueError("Managed SCRIPT operation reference does not match its evidence")
        return result

    def resolve(
        self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        materials: Mapping[str, bytes], context: ToolExecutionContext | None,
    ) -> OwnerBindingResolution:
        del context  # Validation never borrows an unstarted registry or caller authority.
        binding = definition.binding
        if binding.kind != ToolBindingKind.SCRIPT:
            return OwnerBindingResolution(False, False, False, issues=(ToolBindingIssue(
                "script_binding_kind_invalid", binding.ref_id, "The fixed owner only resolves managed SCRIPT bindings."),))
        try:
            if (manifest.package_id != definition.package_id or manifest.package_version != definition.version
                    or manifest.definition_hash != canonical_json_hash(definition.model_dump(mode="json"))):
                raise ValueError("Managed SCRIPT package definition pin mismatch")
            material = ManagedScriptMaterial.from_package(
                definition, manifest, materials,
            )
        except (KeyError, ValueError, UnicodeError, SyntaxError) as exc:
            return OwnerBindingResolution(False, self.command is not None, False, issues=(ToolBindingIssue(
                "script_material_invalid", binding.ref_id,
                "The managed SCRIPT material or callable contract is invalid: " + str(exc)),))
        inventory = self._runtime_inventory()
        if inventory is None:
            return OwnerBindingResolution(True, False, False, issues=(ToolBindingIssue(
                self._inventory_error or "script_packaged_runtime_unavailable", binding.ref_id,
                "The fixed packaged SCRIPT runtime has no verified inventory; no interpreter fallback is used."),))
        issues: list[ToolBindingIssue] = []
        module_dependencies = {item.ref_id: item for item in binding.dependencies if item.kind == "python_module"}
        for name in sorted(set(material.imports) | set(module_dependencies)):
            installed = inventory["modules"].get(name)
            dependency = module_dependencies.get(name)
            if not isinstance(installed, dict) or installed.get("available") is not True:
                issues.append(ToolBindingIssue("script_dependency_unavailable", name,
                                              "This Python module is absent from the verified fixed runtime inventory."))
            elif dependency is not None and (
                dependency.definition_hash is not None
                or dependency.version is not None and dependency.version != installed.get("version")
            ):
                issues.append(ToolBindingIssue("script_dependency_pin_unverified", name,
                                              "The fixed runtime cannot satisfy the declared exact dependency pin."))
        for dependency in binding.dependencies:
            if dependency.kind == "python_module":
                continue
            if not (dependency.kind == "owner_runtime" and dependency.ref_id == RUNTIME_OWNER_ID
                    and dependency.version in {None, RUNTIME_PROFILE} and dependency.definition_hash is None):
                issues.append(ToolBindingIssue("script_external_dependency_unverified", dependency.ref_id,
                                              "No installed owner or service proves this declared dependency; nothing is installed or started."))
        for requirement in manifest.requirements:
            if not (requirement.kind == "owner_runtime" and requirement.requirement_id == RUNTIME_OWNER_ID):
                issues.append(ToolBindingIssue("script_requirement_unverified", requirement.requirement_id,
                                              "This explicit runtime, service, secret or nonportable requirement remains unverified."))
        if not manifest.content_complete or manifest.missing_materials:
            issues.append(ToolBindingIssue("script_content_incomplete", binding.ref_id,
                                          "The owned package does not contain its complete declared material closure."))
        if issues:
            return OwnerBindingResolution(False, True, False, issues=tuple(issues))
        return OwnerBindingResolution(True, True, True, effect_profile=self.effect_profile,
                                      handler=_ManagedScriptHandler(self, material, inventory["deployment"]))

    def check_source_revision(self, definition, manifest, materials, *, previous, old_manifest, old_files):
        """Check a revision of an accepted contract, not runtime availability."""
        if (self.command is None
                or definition.binding.model_dump(exclude={"version", "definition_hash"})
                != previous.binding.model_dump(exclude={"version", "definition_hash"})
                or manifest.requirements != old_manifest.requirements
                or manifest.required_paths != old_manifest.required_paths
                or definition.input_schema != previous.input_schema
                or definition.output_schema != previous.output_schema):
            raise ValueError("Changing the accepted SCRIPT runtime or dependency contract needs its original author.")
        base = ManagedScriptMaterial.from_package(previous, old_manifest, old_files)
        edited = ManagedScriptMaterial.from_package(definition, manifest, materials)
        if base.imports != edited.imports or dict(base.sources).keys() != dict(edited.sources).keys():
            raise ValueError("The edited source must retain the originally verified import closure.")
        return self.effect_profile

    def _execute(
        self, material: ManagedScriptMaterial, arguments: dict[str, Any],
        context: ToolExecutionContext, *, operation_id: str, deployment: str,
        cancellation_check: Callable[[], bool] | None = None,
        admission: Callable[[dict[str, Any]], None] | None = None,
        launch_guard: Callable[[], None] | None = None,
        lineage: Mapping[str, Any] | None = None,
    ) -> ManagedScriptExecution:
        receipt: dict[str, Any] = {
            "receipt_type": "sequence_managed_script_operation", "operation_id": operation_id,
            "parent_operation_id": str(context.current_execution_id), "pin": material.pin(),
            "profile": RUNTIME_PROFILE, "canonical_action_ref": "process.control",
            "deployment": deployment, "status": "not_started", "effect_status": "not_started",
            **dict(lineage or {}),
        }
        cancelled = context.is_cancelled if cancellation_check is None else (
            lambda: context.is_cancelled() or cancellation_check()
        )
        try:
            if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
                raise ValueError("Managed SCRIPT requires an executor-owned parent operation")
            if hashlib.sha256(material.source).hexdigest() != material.source_sha256:
                raise ValueError("Managed SCRIPT source pin changed")
            sources = dict(material.sources)
            pin = script_execution_pin(sources, material.material_path, material.entrypoint)
            if (sources.get(material.material_path) != material.source
                    or pin["definition_hash"] != material.definition_hash
                    or pin["source_tree_sha256"] != material.source_tree_sha256):
                raise ValueError("Managed SCRIPT callable/source-tree pin changed")
            self._receipt_bytes(receipt, reserve_bytes=SCRIPT_RECEIPT_RESULT_RESERVE_BYTES)
            arguments = _json_object(arguments, MAX_ARGUMENT_BYTES)
            if next(Draft202012Validator(json.loads(material.input_schema_json)).iter_errors(arguments), None):
                raise ValueError("Managed SCRIPT input schema mismatch")
            packet = json.dumps({
                "protocol": WORKER_PROTOCOL, "runtime_profile": RUNTIME_PROFILE,
                "ref_id": material.ref_id, "version": material.version,
                "sources": [{"path": path, "source": data.decode("utf-8"), "sha256": hashlib.sha256(data).hexdigest()}
                            for path, data in material.sources],
                "material_path": material.material_path, "entrypoint": material.entrypoint,
                "definition_hash": material.definition_hash, "source_tree_sha256": material.source_tree_sha256,
                "arguments": arguments, "imports": list(material.imports),
            }, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")
            if len(packet) > MAX_INPUT_BYTES:
                raise ValueError("Managed SCRIPT input byte budget exceeded")
            if cancelled():
                return ManagedScriptExecution(ProtocolNodeDispatchStatus.BLOCKED, "script_cancelled_before_start", receipt)
            if self.command is None:
                raise ValueError("Fixed packaged SCRIPT utility is unavailable")
            cwd = self.workspace_root / operation_id
            command = list(self.command)
            launch_cwd = cwd
            if os.name == "nt":
                # CreateProcess cannot use a deep operation directory as its initial cwd.
                command.extend((WINDOWS_OPERATION_SWITCH, windows_operation_pin(cwd, create=True)))
                launch_cwd = Path(command[0]).resolve(strict=True).parent
            else:
                cwd.mkdir(parents=True, exist_ok=True)
        except (ValueError, TypeError, OSError, RecursionError):
            return ManagedScriptExecution(ProtocolNodeDispatchStatus.FAILED, "script_request_invalid", receipt)
        if launch_guard is not None:
            try:
                launch_guard()
            except Exception:
                return ManagedScriptExecution(ProtocolNodeDispatchStatus.BLOCKED,
                                              "script_accepted_binding_changed", receipt)
        if admission is not None:
            try:
                admission({**receipt, "status": "started", "effect_status": "started"})
            except Exception:
                return ManagedScriptExecution(ProtocolNodeDispatchStatus.FAILED, "script_child_admission_not_recorded", receipt)
        try:
            result = self.runner.run(
                command, cwd=launch_cwd, timeout_seconds=self.timeout_seconds,
                cancellation_check=cancelled, input_bytes=packet,
                environment=self._environment(cwd), environment_mode="replace",
            )
        except HubRuntimeError as exc:
            outcome = exc.details.get("outcome") if exc.details else None
            not_started = outcome in {"launch_failed", "not_started"}
            return ManagedScriptExecution(
                ProtocolNodeDispatchStatus.FAILED if not_started else ProtocolNodeDispatchStatus.UNCERTAIN,
                "script_process_not_started" if not_started else f"script_effect_unknown_after_{outcome or 'runner_failure'}",
                {**receipt, "status": "not_started" if not_started else "effect_unknown",
                 "effect_status": "not_started" if not_started else "unknown",
                 "process_outcome": outcome, "exit_code": exc.details.get("exit_code"),
                 "duration_seconds": exc.details.get("duration_seconds"), "process_error_code": exc.code},
            )
        except Exception:
            return ManagedScriptExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "script_process_outcome_unknown",
                                          {**receipt, "status": "effect_unknown", "effect_status": "unknown"})
        return self._observed_result(material, receipt, result)

    @staticmethod
    def _observed_result(
        material: ManagedScriptMaterial, receipt: dict[str, Any], result: ProcessResult,
    ) -> ManagedScriptExecution:
        observed = {**receipt, "exit_code": result.exit_code, "process_outcome": result.outcome,
                    "duration_seconds": result.duration_seconds,
                    "stdout_sha256": hashlib.sha256(result.stdout.encode("utf-8")).hexdigest(),
                    "stderr_sha256": hashlib.sha256(result.stderr.encode("utf-8")).hexdigest()}
        try:
            envelope = json.loads(result.stdout)
            if not isinstance(envelope, dict) or envelope.get("protocol") != WORKER_PROTOCOL:
                raise ValueError("Invalid fixed worker envelope")
            observed.update({"worker_status": envelope.get("status"),
                             "worker_reason": envelope.get("reason_code")})
            worker_error = envelope.get("request_error")
            if isinstance(worker_error, str) and len(worker_error) <= 1024:
                observed["worker_request_error"] = worker_error
            if (result.exit_code in {2, 3} and envelope.get("status") == "failed"
                    and envelope.get("user_code_started") is False):
                return ManagedScriptExecution(ProtocolNodeDispatchStatus.FAILED,
                    "script_worker_not_started", {**observed, "status": "not_started", "effect_status": "not_started"})
            if (result.outcome != "completed" or result.exit_code != 0
                    or envelope.get("status") != "completed" or envelope.get("user_code_started") is not True):
                raise ValueError("Fixed worker did not successfully exit")
            output = _json_object(envelope.get("output"), 256 * 1024)
            if next(Draft202012Validator(json.loads(material.output_schema_json)).iter_errors(output), None):
                raise ValueError("Managed SCRIPT output schema mismatch")
        except (ValueError, TypeError, RecursionError):
            return ManagedScriptExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "script_process_result_unconfirmed",
                                          {**observed, "status": "effect_unknown", "effect_status": "unknown"})
        return ManagedScriptExecution(ProtocolNodeDispatchStatus.COMPLETED, "script_operation_completed",
            {**observed, "status": "succeeded", "effect_status": "process_completed",
             "result_hash": canonical_json_hash(output)}, output)


@dataclass(frozen=True, slots=True)
class _ManagedScriptHandler:
    owner: ManagedScriptOwner
    material: ManagedScriptMaterial
    deployment: str

    def managed_pin(self) -> dict[str, Any]:
        return self.material.pin()

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        if not isinstance(context, ToolExecutionContext) or context.current_execution_id is None:
            raise HubRuntimeError(SCRIPT_BLOCKED, "Managed code has no executor-owned operation binding.")
        operation_id = _operation_id(str(context.current_execution_id), self.material.definition_hash)
        result = self.owner._execute(self.material, arguments, context, operation_id=operation_id,
                                     deployment=self.deployment)
        result_ref: str | None = None
        receipt_hash: str | None = None
        if "process_outcome" in result.receipt or result.status == ProtocolNodeDispatchStatus.UNCERTAIN:
            try:
                result_ref, receipt_hash = self.owner._persist_operation_receipt(result.receipt)
            except (OSError, ValueError):
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                    "The observed managed SCRIPT operation receipt could not be durably stored.",
                    details={"reason_code": "script_process_receipt_not_recorded", "script_receipt": result.receipt},
                )
        if result.status != ProtocolNodeDispatchStatus.COMPLETED:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN if result.status == ProtocolNodeDispatchStatus.UNCERTAIN else SCRIPT_INVALID,
                "The managed SCRIPT process did not produce a confirmed result.",
                details={"reason_code": result.reason_code, "script_receipt": result.receipt},
            )
        return CapabilityHandlerResult(output=result.output, effect_receipt=ToolEffectReceipt(
            receipt_id=operation_id, owner_id=RUNTIME_OWNER_ID, effect_identity=operation_id,
            committed_at=utc_now(), result_ref=result_ref, result_hash=receipt_hash,
        ))


@dataclass(frozen=True, slots=True)
class ManagedScriptNodePort:
    owner: ManagedScriptOwner
    binding_resolver: Callable[[ProtocolNodeDispatchRequest], OwnerBindingResolution]
    authorizer: Callable[[ToolExecutionContext, str], str | None]
    invocation_journal: ProtocolInvocationJournal
    argument_resolver: Callable[[ProtocolNodeDispatchRequest], Mapping[str, Any]] | None = None

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        context = request.owner_context
        if (not isinstance(context, ToolExecutionContext) or context.current_execution_id is None
                or request.protocol_invocation_id is None or request.node_attempt < 1):
            return _node_result(ProtocolNodeDispatchStatus.BLOCKED, "script_parent_operation_binding_missing")
        try:
            from ..capabilities.tool_package_provider import OwnedToolBindingHandler
            from .material_execution import MaterialExecutionBindingHandler

            resolution = self.binding_resolver(request)
            handler = resolution.handler
            guarded_handler = handler if isinstance(handler, (OwnedToolBindingHandler, MaterialExecutionBindingHandler)) else None
            if guarded_handler is not None:
                handler = guarded_handler.unwrap_owner_handler(self.owner, context)
            if (not resolution.execution_admissible or not isinstance(handler, _ManagedScriptHandler)
                    or handler.owner is not self.owner or resolution.effect_profile != self.owner.effect_profile
                    or (guarded_handler is None and handler.deployment != "source_test_only")):
                return _node_result(ProtocolNodeDispatchStatus.BLOCKED, "script_accepted_binding_unavailable")
            reason = self.authorizer(context, "process.control")
            if reason is not None:
                return _node_result(ProtocolNodeDispatchStatus.BLOCKED, reason)
            arguments = dict(self.argument_resolver(request)) if self.argument_resolver is not None else {
                key: value for key, value in request.context.items() if not key.startswith("_")
            }
        except Exception:
            return _node_result(ProtocolNodeDispatchStatus.BLOCKED, "script_accepted_binding_unavailable")
        invocation_id = request.protocol_invocation_id
        operation_id = _operation_id(str(context.current_execution_id), invocation_id,
                                    request.node.node_id, str(request.node_attempt), handler.material.definition_hash)
        result = self.owner._execute(
            handler.material, arguments, context, operation_id=operation_id, deployment=handler.deployment,
            cancellation_check=request.cancellation_check,
            launch_guard=(
                (lambda: guarded_handler.assert_current_binding(context))
                if guarded_handler is not None else None
            ),
            lineage={"protocol_invocation_id": invocation_id, "protocol_id": request.protocol.protocol_id,
                     "protocol_version": request.protocol.version, "protocol_node_id": request.node.node_id,
                     "node_attempt": request.node_attempt},
            admission=lambda receipt: self.invocation_journal.record_node(
                invocation_id, node_id=request.node.node_id, status="child_started", receipt=receipt),
        )
        if result.reason_code != "script_child_admission_not_recorded":
            try:
                self.invocation_journal.record_node(invocation_id, node_id=request.node.node_id,
                                                  status=f"child_{result.status.value}", receipt=result.receipt)
            except Exception:
                result = ManagedScriptExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "script_child_result_not_recorded",
                                                {**result.receipt, "status": "effect_unknown", "effect_status": "unknown"})
        return ProtocolNodeDispatchResult(status=result.status, reason_code=result.reason_code,
            message="The managed SCRIPT owner returned the observed process outcome.",
            output=result.output, child_receipt=result.receipt)


def _operation_id(*parts: str) -> str:
    return "seqop_" + hashlib.sha256("\0".join(parts).encode("utf-8")).hexdigest()[:32]


def _node_result(status: ProtocolNodeDispatchStatus, reason_code: str) -> ProtocolNodeDispatchResult:
    return ProtocolNodeDispatchResult(status=status, reason_code=reason_code,
                                     message="The managed SCRIPT node could not start its exact owner binding.")
