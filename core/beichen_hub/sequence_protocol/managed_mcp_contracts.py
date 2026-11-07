"""Typed MCP connection pins verified by the original execution owner."""
from __future__ import annotations

import json
import os
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Literal
from urllib.parse import urlsplit

from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.tool_package_contracts import OwnerEffectProfile, validate_object_schema
from ..contracts import CapabilityAccessProfile, CapabilitySideEffect, canonical_json_hash
from ..governance.contracts import HardPermission


MCP_SDK_VERSION = "2.3.0"
MCP_HTTPX_VERSION = "2.13.1"
MCP_OWNER_ID = "beichen.sequence.managed_mcp"
MAX_MCP_ARGUMENT_BYTES = 256 * 1024
MAX_MCP_RESULT_BYTES = 256 * 1024
MAX_MCP_FRAME_BYTES = 512 * 1024
MAX_MCP_SESSION_BYTES = 2 * 1024 * 1024
MAX_MCP_DIAGNOSTIC_BYTES = 64 * 1024
_IDENTIFIER = re.compile(r"^[A-Za-z0-9_.-]{1,256}$")


def exact_identifier(value: str) -> str:
    if not isinstance(value, str) or _IDENTIFIER.fullmatch(value) is None:
        raise ValueError("MCP requires an exact public owner identifier")
    return value


def exact_text(value: str, limit: int = 128) -> str:
    if (not isinstance(value, str) or not 1 <= len(value) <= limit or value != value.strip()
            or any(ord(char) < 32 for char in value)):
        raise ValueError("MCP names and versions must be finite exact strings")
    return value


def bounded_json_object(value: Any, limit: int) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ValueError("MCP requires a JSON object")
    encoded = json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    if len(encoded.encode("utf-8")) > limit:
        raise ValueError("MCP JSON byte budget exceeded")
    stack: list[tuple[Any, int]] = [(value, 0)]
    count = 0
    while stack:
        item, depth = stack.pop()
        count += 1
        if depth > 32 or count > 16384:
            raise ValueError("MCP JSON structural budget exceeded")
        if isinstance(item, dict):
            if any(not isinstance(key, str) for key in item):
                raise ValueError("MCP JSON object keys must be strings")
            stack.extend((child, depth + 1) for child in item.values())
        elif isinstance(item, list):
            stack.extend((child, depth + 1) for child in item)
    return json.loads(encoded)


@dataclass(frozen=True, slots=True)
class McpProgramArtifact:
    path: Path = field(repr=False)
    sha256: str

    def __post_init__(self) -> None:
        if not self.path.is_absolute() or re.fullmatch(r"[0-9a-f]{64}", self.sha256) is None:
            raise ValueError("An installed MCP program needs its absolute owner path and exact byte pin")


@dataclass(frozen=True, slots=True)
class McpConnection:
    connection_id: str
    version: str
    transport: Literal["stdio", "streamable_http"]
    server_name: str
    server_version: str
    command: tuple[str, ...] = field(default=(), repr=False)
    cwd: Path | None = field(default=None, repr=False)
    artifacts: tuple[McpProgramArtifact, ...] = field(default=(), repr=False)
    endpoint: str | None = field(default=None, repr=False)
    public_environment: tuple[tuple[str, str], ...] = field(default=(), repr=False)
    credential_binding_required: bool = False
    timeout_seconds: float = 30.0
    frame_limit_bytes: int = MAX_MCP_FRAME_BYTES
    session_limit_bytes: int = MAX_MCP_SESSION_BYTES
    diagnostic_limit_bytes: int = MAX_MCP_DIAGNOSTIC_BYTES
    runtime_profile: Literal["managed_python_factory_stdio_v1"] | None = None

    def __post_init__(self) -> None:
        exact_identifier(self.connection_id)
        for value in (self.version, self.server_name, self.server_version):
            exact_text(value)
        if not 0 < self.timeout_seconds <= 180:
            raise ValueError("MCP session timeout exceeds the finite owner bounds")
        if (not 1024 <= self.frame_limit_bytes <= MAX_MCP_FRAME_BYTES
                or not self.frame_limit_bytes <= self.session_limit_bytes <= MAX_MCP_SESSION_BYTES
                or not 1024 <= self.diagnostic_limit_bytes <= MAX_MCP_DIAGNOSTIC_BYTES):
            raise ValueError("MCP transport byte budgets are invalid")
        if self.transport == "stdio":
            if (not self.command or not Path(self.command[0]).is_absolute()
                    or self.cwd is None or not self.cwd.is_absolute() or self.endpoint is not None
                    or not self.artifacts or Path(self.command[0]) not in {item.path for item in self.artifacts}):
                raise ValueError("stdio MCP needs an installed, byte-pinned program and explicit owner cwd")
            if any(not isinstance(item, str) or "\0" in item for item in self.command):
                raise ValueError("Invalid installed MCP process arguments")
        elif self.transport == "streamable_http":
            if self.endpoint is None or self.command or self.cwd is not None or self.artifacts or self.public_environment:
                raise ValueError("HTTP MCP cannot select a local process")
            parsed = urlsplit(self.endpoint)
            if (parsed.username is not None or parsed.password is not None or parsed.query or parsed.fragment
                    or parsed.scheme not in {"https", "http"} or not parsed.hostname
                    or parsed.scheme == "http" and parsed.hostname not in {"localhost", "127.0.0.1", "::1"}):
                raise ValueError("MCP endpoints require verified TLS, except explicit loopback fixtures")
        else:
            raise ValueError("Unsupported MCP transport")
        if self.runtime_profile is not None and self.transport != "stdio":
            raise ValueError("A fixed managed MCP server only uses stdio")
        env_names: set[str] = set()
        for name, value in self.public_environment:
            if (re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,127}", name) is None or name.upper() in env_names
                    or not isinstance(value, str) or "\0" in value or len(value) > 8192):
                raise ValueError("Invalid MCP owner public environment")
            env_names.add(name.upper())

    def public_pin(self) -> dict[str, Any]:
        configuration = {
            "transport": self.transport, "command": list(self.command), "cwd": str(self.cwd) if self.cwd else None,
            "artifacts": [{"path": str(item.path), "sha256": item.sha256} for item in self.artifacts],
            "endpoint": self.endpoint, "public_environment": list(self.public_environment),
            "credential_binding_required": self.credential_binding_required,
            "timeout_seconds": self.timeout_seconds, "frame_limit_bytes": self.frame_limit_bytes,
            "session_limit_bytes": self.session_limit_bytes, "diagnostic_limit_bytes": self.diagnostic_limit_bytes,
        }
        if self.runtime_profile is not None:
            configuration["runtime_profile"] = self.runtime_profile
        configuration_hash = canonical_json_hash(configuration)
        pin = {"connection_id": self.connection_id, "version": self.version, "transport": self.transport,
                "server_name": self.server_name, "server_version": self.server_version,
                "configuration_hash": configuration_hash}
        if self.runtime_profile is not None:
            pin["runtime_profile"] = self.runtime_profile
        return pin

    def environment(self) -> dict[str, str]:
        # Only ordinary OS process support is inherited, never the Hub/PG/model environment.
        names = ("SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT",
                 "APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "TEMP", "TMP") if os.name == "nt" else (
            "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR",
        )
        env = {name: os.environ[name] for name in names if name in os.environ and not os.environ[name].startswith("()")}
        env["PATH"] = os.pathsep.join(dict.fromkeys(str(item.path.parent) for item in self.artifacts))
        env.update(self.public_environment)
        return env


@dataclass(frozen=True, slots=True)
class AcceptedMcpTool:
    ref_id: str
    version: str
    connection: McpConnection
    tool_name: str
    input_schema_json: str
    server_output_schema_json: str | None
    source_owner_id: str
    source_policy_ref: str
    business_effect_profile: OwnerEffectProfile
    result_scope: Literal["mcp_call", "original_owner_commit"] = "original_owner_commit"
    effect_receipt_reader: Callable[[Mapping[str, Any], str], ToolEffectReceipt | None] | None = field(default=None, repr=False, compare=False)

    def __post_init__(self) -> None:
        for value in (self.ref_id, self.tool_name, self.source_owner_id, self.source_policy_ref):
            exact_identifier(value)
        exact_text(self.version)
        validate_object_schema(json.loads(self.input_schema_json))
        if self.server_output_schema_json is not None:
            validate_object_schema(json.loads(self.server_output_schema_json))
        profile = self.business_effect_profile
        if profile.canonical_action_ref is not None:
            HardPermission(profile.canonical_action_ref)
        if (profile.side_effect not in {CapabilitySideEffect.NONE, CapabilitySideEffect.READ}
                and profile.canonical_action_ref is None):
            raise ValueError("An MCP business effect requires its original owner's canonical action")

    @property
    def input_schema(self) -> dict[str, Any]:
        return json.loads(self.input_schema_json)

    @property
    def server_output_schema(self) -> dict[str, Any] | None:
        return json.loads(self.server_output_schema_json) if self.server_output_schema_json else None

    @property
    def output_schema(self) -> dict[str, Any]:
        return {"type": "object", "properties": {
            "content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
            "structuredContent": self.server_output_schema or {}, "isError": {"type": "boolean"},
            "_meta": {"type": "object"},
        }, "required": ["content", "isError"] + (["structuredContent"] if self.server_output_schema is not None else []),
            "additionalProperties": False}

    @property
    def effect_profile(self) -> OwnerEffectProfile:
        business = self.business_effect_profile
        if (self.connection.transport == "stdio"
                and business.side_effect in {CapabilitySideEffect.NONE, CapabilitySideEffect.READ}):
            return OwnerEffectProfile(side_effect=CapabilitySideEffect.PROCESS, canonical_action_ref="process.control",
                access_profile=CapabilityAccessProfile.EFFECTFUL, failure_policy=business.failure_policy,
                timeout_seconds=self.connection.timeout_seconds + 8.0, allowed_control_modes=business.allowed_control_modes)
        return OwnerEffectProfile(side_effect=business.side_effect, canonical_action_ref=business.canonical_action_ref,
            access_profile=business.access_profile, failure_policy=business.failure_policy,
            timeout_seconds=self.connection.timeout_seconds + 8.0, allowed_control_modes=business.allowed_control_modes)

    def descriptor_pin(self) -> dict[str, Any]:
        return {"name": self.tool_name, "inputSchema": self.input_schema, "outputSchema": self.server_output_schema}

    def public_pin(self) -> dict[str, Any]:
        business = self.business_effect_profile
        return {"ref_id": self.ref_id, "version": self.version, "connection": self.connection.public_pin(),
                "descriptor_hash": canonical_json_hash(self.descriptor_pin()), "tool_name": self.tool_name,
                "input_schema_hash": canonical_json_hash(self.input_schema),
                "output_schema_hash": canonical_json_hash(self.server_output_schema),
                "source_owner_id": self.source_owner_id, "source_policy_ref": self.source_policy_ref,
                "business_side_effect": business.side_effect.value, "business_canonical_action_ref": business.canonical_action_ref,
                "business_access_profile": business.access_profile.value, "business_failure_policy": business.failure_policy.value,
                "business_allowed_control_modes": [item.value for item in business.allowed_control_modes],
                "result_scope": self.result_scope}

    @property
    def binding_hash(self) -> str:
        return canonical_json_hash(self.public_pin())
