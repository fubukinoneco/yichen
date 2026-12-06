"""Explicit MCP registration admission; ordinary binding resolution never connects."""
from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, Literal, TYPE_CHECKING

from pydantic import Field, field_validator

from ..capabilities.provider import ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    OwnerBindingResolution, OwnerEffectProfile, ToolBindingIssue, ToolBindingKind,
    ToolPackageDefinition, ToolPackageManifest,
)
from ..contracts import CapabilityAccessProfile, CapabilitySideEffect, canonical_json_hash
from ..contracts.common import ContractModel
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .managed_mcp_client import McpSessionBlocked
from .managed_mcp_contracts import (
    MCP_OWNER_ID, AcceptedMcpTool, McpConnection, McpProgramArtifact, bounded_json_object,
)
from .package_archive import material_path, read_owned_file
from .managed_mcp_server_worker import (
    MCP_SERVER_IMPORTS, MCP_SERVER_MANIFEST, MCP_SERVER_PROFILE, MCP_WORKER_PROTOCOL,
)

if TYPE_CHECKING:
    from .managed_mcp_owner import ManagedMcpOwner


MCP_CONFIG_PATH = "materials/mcp_connection.json"
_LEGACY_RECEIPT = "admission_receipt.json"
_RECEIPT_TYPE = "managed_mcp_registration_admission"
_EXACT_DISCOVERY_REQUIRED = "No original owner discovery receipt proves this exact MCP configuration"
_MAX_RECEIPT_BYTES = 256 * 1024


class McpCandidateArtifact(ContractModel):
    path: str = Field(min_length=1, max_length=4096)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @field_validator("path")
    @classmethod
    def absolute_program(cls, value: str) -> str:
        if not Path(value).is_absolute() or "\0" in value:
            raise ValueError("An explicit MCP program artifact must be an absolute original-owner path")
        return value


class McpMaterialArgument(ContractModel):
    material_path: str

    @field_validator("material_path")
    @classmethod
    def owned_path(cls, value: str) -> str:
        value = material_path(value)
        if not value.startswith("materials/") or value == MCP_CONFIG_PATH:
            raise ValueError("MCP server arguments reference exact package-owned material")
        return value


class McpCandidateConfig(ContractModel):
    configuration_version: Literal[1] = 1
    transport: Literal["stdio"] = "stdio"
    connection_id: str
    connection_version: str
    server_name: str
    server_version: str
    tool_name: str
    program: McpCandidateArtifact
    additional_program_artifacts: list[McpCandidateArtifact] = Field(default_factory=list, max_length=32)
    arguments: list[str | McpMaterialArgument] = Field(default_factory=list, max_length=128)
    server_output_schema: dict[str, Any] | None = None
    timeout_seconds: float = Field(default=30, gt=0, le=180)

    @field_validator("arguments")
    @classmethod
    def finite_arguments(cls, value: list[str | McpMaterialArgument]) -> list[str | McpMaterialArgument]:
        if any(isinstance(item, str) and (len(item) > 4096 or "\0" in item) for item in value):
            raise ValueError("MCP program arguments exceed their finite owner bounds")
        return value


class McpManagedServerConfig(ContractModel):
    configuration_version: Literal[2] = 2
    transport: Literal["stdio"] = "stdio"
    runtime_profile: Literal["managed_python_factory_stdio_v1"] = MCP_SERVER_PROFILE
    connection_id: str
    connection_version: str
    server_name: str
    server_version: str
    tool_name: str
    server_material_path: str
    server_factory: str = "create_server"
    server_output_schema: dict[str, Any] | None = None
    timeout_seconds: float = Field(default=30, gt=0, le=180)

    @field_validator("server_material_path")
    @classmethod
    def python_entry(cls, value: str) -> str:
        value = McpMaterialArgument.owned_path(value)
        if not value.endswith(".py"):
            raise ValueError("The finite MCP factory entry must be an owned Python source member")
        return value


def candidate_configuration(raw: bytes) -> McpCandidateConfig | McpManagedServerConfig:
    body = bounded_json_object(json.loads(raw), 64 * 1024)
    return (McpManagedServerConfig.model_validate(body) if body.get("configuration_version") == 2
            else McpCandidateConfig.model_validate(body))


def _candidate(owner: ManagedMcpOwner, definition: ToolPackageDefinition,
               materials: Mapping[str, bytes]) -> tuple[AcceptedMcpTool, Path, dict[str, bytes]]:
    if definition.binding.kind != ToolBindingKind.MCP or definition.binding.version is None:
        raise ValueError("An exact MCP binding is required")
    raw = materials.get(MCP_CONFIG_PATH)
    if raw is None or len(raw) > 64 * 1024:
        raise ValueError("The fixed typed MCP configuration material is missing or oversized")
    config = candidate_configuration(raw)
    owned: dict[str, bytes] = {}
    for path, data in materials.items():
        if path.startswith("materials/"):
            owned[material_path(path)] = data
    digest = canonical_json_hash({"configuration": config.model_dump(mode="json"),
        "materials": {path: hashlib.sha256(data).hexdigest() for path, data in sorted(owned.items())}})
    root = owner.workspace_root / "admissions" / digest
    if isinstance(config, McpManagedServerConfig):
        from .managed_script_worker import BUNDLED_IMPORTS, declared_source_layout

        if len(owned) > 256:
            raise ValueError("The finite MCP server exceeds its owned member budget")
        _, imports = declared_source_layout({path: data for path, data in owned.items() if path.endswith(".py")},
                                             config.server_material_path, config.server_factory)
        if any(name.split(".")[0] not in {item.split(".")[0] for item in (*BUNDLED_IMPORTS, *MCP_SERVER_IMPORTS)}
               for name in imports):
            raise ValueError("An MCP factory import is not carried by the declared installed runtime profile")
        packet = {"protocol": MCP_WORKER_PROTOCOL, "runtime_profile": config.runtime_profile,
                  "server_name": config.server_name, "server_version": config.server_version,
                  "material_path": config.server_material_path, "factory": config.server_factory,
                  "members": [{"path": path, "sha256": hashlib.sha256(data).hexdigest()}
                              for path, data in sorted(owned.items())]}
        owned[MCP_SERVER_MANIFEST] = json.dumps(packet, sort_keys=True, allow_nan=False,
                                               separators=(",", ":")).encode("utf-8")
        artifacts = list(owner.server_runtime.artifacts())
        command = [*owner.server_runtime.command(), "--manifest", str(root / MCP_SERVER_MANIFEST)]
    else:
        program_artifacts = (config.program, *config.additional_program_artifacts)
        if len({item.path for item in program_artifacts}) != len(program_artifacts):
            raise ValueError("MCP program artifacts must have unique exact paths")
        artifacts = [McpProgramArtifact(Path(item.path), item.sha256) for item in program_artifacts]
        command = [config.program.path]
        for argument in config.arguments:
            if isinstance(argument, McpMaterialArgument):
                if argument.material_path not in owned:
                    raise ValueError("An MCP server source material is missing")
                command.append(str(root / argument.material_path))
            else:
                if Path(argument).is_absolute() and Path(argument) not in {item.path for item in artifacts}:
                    raise ValueError("Absolute file arguments require explicit program artifact pins")
                command.append(argument)
    artifacts.extend(McpProgramArtifact(root / path, hashlib.sha256(data).hexdigest()) for path, data in sorted(owned.items()))
    connection = McpConnection(connection_id=config.connection_id, version=config.connection_version,
        transport="stdio", server_name=config.server_name, server_version=config.server_version,
        command=tuple(command), cwd=root, artifacts=tuple(artifacts), timeout_seconds=config.timeout_seconds,
        runtime_profile=config.runtime_profile if isinstance(config, McpManagedServerConfig) else None)
    target = AcceptedMcpTool(ref_id=definition.binding.ref_id, version=definition.binding.version,
        connection=connection, tool_name=config.tool_name, input_schema_json=json.dumps(definition.input_schema),
        server_output_schema_json=json.dumps(config.server_output_schema) if config.server_output_schema is not None else None,
        source_owner_id=MCP_OWNER_ID, source_policy_ref="process.control",
        business_effect_profile=OwnerEffectProfile(side_effect=CapabilitySideEffect.PROCESS,
            canonical_action_ref="process.control", access_profile=CapabilityAccessProfile.EFFECTFUL), result_scope="mcp_call")
    if definition.output_schema != target.output_schema:
        raise ValueError("The package output must be the original MCP result envelope with the exact server schema")
    return target, root, owned


def candidate_target(owner: ManagedMcpOwner, definition: ToolPackageDefinition,
                     materials: Mapping[str, bytes]) -> AcceptedMcpTool:
    return _candidate(owner, definition, materials)[0]


def _receipt_path(root: Path, target: AcceptedMcpTool) -> Path:
    if target.connection.runtime_profile == MCP_SERVER_PROFILE:
        return root / f"admission_{target.binding_hash}_receipt.json"
    return root / _LEGACY_RECEIPT


def _read_receipt(path: Path) -> dict[str, Any] | None:
    try:
        value = json.loads(read_owned_file(path, max_bytes=_MAX_RECEIPT_BYTES))
    except FileNotFoundError:
        return None
    if not isinstance(value, dict):
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    return value


def _proves_discovery(evidence: dict[str, Any], target: AcceptedMcpTool, binding_hash: str) -> bool:
    observed = evidence.get("mcp_receipt")
    if not isinstance(observed, dict) or not isinstance(observed.get("transport"), dict):
        return False
    return (evidence.get("status") == "admitted" and evidence.get("binding_hash") == binding_hash
            and observed.get("reason_code") == "mcp_discovery_completed" and observed.get("call_count") == 0
            and observed.get("observed_descriptor_hash") == canonical_json_hash(target.descriptor_pin())
            and observed["transport"].get("process_exit_verified") is True)


def _attempt_paths(root: Path, operation: str, binding_hash: str) -> tuple[Path, Path]:
    attempt_id = hashlib.sha256((operation + "\0" + binding_hash).encode()).hexdigest()
    return root / f"attempt_{attempt_id}_started.json", root / f"attempt_{attempt_id}_receipt.json"


def _validate_fixed_discovery(root: Path, target: AcceptedMcpTool, evidence: dict[str, Any], pin: dict[str, Any]) -> None:
    operation, binding_hash = evidence.get("operation_id"), canonical_json_hash(pin)
    if (not isinstance(operation, str) or not operation or "\0" in operation
            or evidence.get("receipt_type") != _RECEIPT_TYPE or evidence.get("pin") != pin
            or not _proves_discovery(evidence, target, binding_hash)):
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    observed = evidence["mcp_receipt"]
    if (observed.get("pin") != pin or observed.get("initialization_observed") is not True
            or observed.get("observed_descriptor") != target.descriptor_pin()
            or observed.get("call_started") is not False or observed.get("automatic_replay") is not False
            or type(observed["call_count"]) is not int or observed["transport"].get("opened") is not True
            or observed["transport"].get("closed") is not True):
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    marker, receipt = _attempt_paths(root, operation, binding_hash)
    if (_read_receipt(marker) != {"operation_id": operation, "binding_hash": binding_hash, "status": "connection_pending",
                                 "receipt_type": _RECEIPT_TYPE, "pin": pin}
            or _read_receipt(receipt) != evidence):
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)


def _validate_stale_receipt(root: Path, target: AcceptedMcpTool, legacy: dict[str, Any]) -> None:
    old_pin = legacy.get("pin")
    new_pin = target.public_pin()
    old_connection = old_pin.get("connection") if isinstance(old_pin, dict) else None
    old_config = old_connection.get("configuration_hash") if isinstance(old_connection, dict) else None
    new_config = new_pin["connection"]["configuration_hash"]
    if (not isinstance(old_config, str) or not re.fullmatch(r"[0-9a-f]{64}", old_config) or old_config == new_config
            or {**old_pin, "connection": {**old_connection, "configuration_hash": new_config}} != new_pin):
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    _validate_fixed_discovery(root, target, legacy, old_pin)


def _existing_admission(root: Path, target: AcceptedMcpTool, *,
                        rediscover_stale_binding: bool = False) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
    path = _receipt_path(root, target)
    exact = _read_receipt(path)
    if exact is not None:
        if path.name != _LEGACY_RECEIPT:
            _validate_fixed_discovery(root, target, exact, target.public_pin())
        elif not _proves_discovery(exact, target, target.binding_hash):
            raise ValueError(_EXACT_DISCOVERY_REQUIRED)
        return exact, None
    if path.name == _LEGACY_RECEIPT:
        return None, None
    legacy = _read_receipt(root / _LEGACY_RECEIPT)
    if legacy is None:
        return None, None
    if legacy.get("binding_hash") == target.binding_hash:
        _validate_fixed_discovery(root, target, legacy, target.public_pin())
        return legacy, None
    if not rediscover_stale_binding:
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    # Historical evidence only identifies the original binding; it never admits this one.
    _validate_stale_receipt(root, target, legacy)
    return None, legacy


def restored_candidate_admission(owner: ManagedMcpOwner, definition: ToolPackageDefinition,
                                 materials: Mapping[str, bytes]) -> tuple[AcceptedMcpTool, dict[str, Any]]:
    target, root, _ = _candidate(owner, definition, materials)
    if definition.binding.definition_hash != target.binding_hash:
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    evidence, _ = _existing_admission(root, target)
    if evidence is None:
        raise ValueError(_EXACT_DISCOVERY_REQUIRED)
    return target, evidence


def admit_candidate(owner: ManagedMcpOwner, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                    materials: Mapping[str, bytes], context: ToolExecutionContext,
                    admission: Callable[[dict[str, Any]], None] | None = None,
                    operation_id: str | None = None,
                    extra_authorizer: Callable[[ToolExecutionContext, str], str | None] | None = None,
                    rediscover_stale_binding: bool = False) -> OwnerBindingResolution:
    def blocked(code: str, message: str) -> OwnerBindingResolution:
        return OwnerBindingResolution(False, True, False,
            issues=(ToolBindingIssue(code, definition.binding.ref_id, message),))

    try:
        target, root, owned = _candidate(owner, definition, materials)
        if definition.binding.definition_hash != target.binding_hash:
            return blocked("mcp_binding_pin_required", f"Use the exact MCP owner binding pin {target.binding_hash}.")
        if (not manifest.content_complete or manifest.missing_materials
                or manifest.definition_hash != canonical_json_hash(definition.model_dump(mode="json"))):
            return blocked("mcp_admission_manifest_invalid", "MCP admission requires the complete original immutable candidate.")
        declared = owner._resolve_target(target, definition, manifest, admitted=False)
        if {item.reason_code for item in declared.issues} != {"mcp_connection_admission_required"}:
            return declared
        owner._authorize(target, context, extra_authorizer)
        existing, stale = _existing_admission(root, target, rediscover_stale_binding=rediscover_stale_binding)
        if existing is not None:
            return owner.resolve(definition=definition, manifest=manifest, materials=materials, context=context)
        operation = operation_id if operation_id is not None else str(context.current_execution_id)
        marker_path, result_path = _attempt_paths(root, operation, target.binding_hash)
        prior_attempts = [(marker_path, result_path)]
        if stale is not None:
            prior_attempts.append(_attempt_paths(root, operation, stale["binding_hash"]))
        for prior_marker, prior_result in prior_attempts:
            try:
                prior_marker.lstat()
            except FileNotFoundError:
                continue
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "This original MCP admission operation was already started and cannot be replayed.",
                details={"reason_code": "mcp_admission_replay_forbidden", "mcp_receipt": _read_receipt(prior_result)})
        if stale is None:
            root.mkdir(parents=True, exist_ok=True)
        for path, data in owned.items():
            destination = root / path
            if stale is not None or destination.exists():
                if read_owned_file(destination, max_bytes=max(1, len(data))) != data:
                    return blocked("mcp_admission_material_changed", "Existing owner deployment does not equal its exact material pin.")
            else:
                destination.parent.mkdir(parents=True, exist_ok=True)
                with destination.open("xb") as stream:
                    stream.write(data)

        def authorized() -> None:
            owner._authorize(target, context, extra_authorizer)

        def before_connect() -> None:
            authorized()
            marker = {"operation_id": operation, "binding_hash": target.binding_hash, "status": "connection_pending",
                      "receipt_type": _RECEIPT_TYPE, "pin": target.public_pin()}
            owner._write_immutable(marker_path, marker)
            if admission is not None:
                try:
                    admission(marker)
                except Exception:
                    raise McpSessionBlocked("mcp_admission_not_recorded") from None

        outcome = owner.client.call(target, {}, cancellation_check=context.is_cancelled,
            before_connect=before_connect, before_call=authorized, discover_only=True)
        evidence = {"receipt_type": _RECEIPT_TYPE, "operation_id": operation,
            "binding_hash": target.binding_hash, "pin": target.public_pin(), "mcp_receipt": outcome.receipt,
            "status": "admitted" if outcome.reason_code == "mcp_discovery_completed" else "not_admitted"}
        try:
            owner._write_immutable(result_path, evidence)
        except (OSError, ValueError, TypeError) as exc:
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "The observed MCP admission receipt could not be durably recorded.",
                details={"reason_code": "mcp_admission_receipt_not_recorded", "mcp_receipt": evidence}) from exc
        if evidence["status"] != "admitted":
            if outcome.receipt.get("transport", {}).get("opened"):
                raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                    "The registration session started a real MCP process without confirming its accepted binding.",
                    details={"reason_code": outcome.reason_code, "mcp_receipt": evidence})
            return blocked(outcome.reason_code, "The real MCP initialization/list/close did not confirm its exact owner binding.")
        try:
            owner._write_immutable(_receipt_path(root, target), evidence)
        except (OSError, ValueError, TypeError) as exc:
            raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "The observed MCP binding could not be durably admitted.",
                details={"reason_code": "mcp_admission_receipt_not_recorded", "mcp_receipt": evidence}) from exc
        return owner.resolve(definition=definition, manifest=manifest, materials=materials, context=context)
    except McpSessionBlocked as exc:
        return blocked(exc.reason_code, "The original current action policy did not admit MCP registration.")
    except (ValueError, TypeError, OSError):
        return blocked("mcp_candidate_configuration_invalid", "The typed original MCP configuration, materials or owner evidence is invalid.")
