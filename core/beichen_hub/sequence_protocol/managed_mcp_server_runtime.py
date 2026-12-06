"""Installed fixed MCP runtime selection and bounded, effect-free-code preflight."""
from __future__ import annotations

import hashlib
import json
import sys
import threading
from pathlib import Path
from typing import TYPE_CHECKING

from ..capabilities.engineering.config import EngineeringConfig
from ..capabilities.engineering.process import ControlledProcessRunner
from ..errors import HubRuntimeError
from .managed_mcp_client import McpSessionBlocked
from .managed_mcp_contracts import McpConnection, McpProgramArtifact
from .managed_mcp_server_worker import (
    MCP_RUNTIME_DISTRIBUTIONS, MCP_SERVER_MANIFEST, MCP_SERVER_PROFILE, MCP_WORKER_PROTOCOL, MCP_WORKER_SWITCH,
)
from .package_archive import MAX_PACKAGE_BYTES, read_owned_file

if TYPE_CHECKING:
    from collections.abc import Mapping
    from typing import Any, Protocol

    class _Cancellation(Protocol):
        def is_cancelled(self) -> bool: ...


class ManagedMcpServerRuntime:
    def __init__(self, *, runner: ControlledProcessRunner | None = None) -> None:
        self.runner = runner or ControlledProcessRunner(EngineeringConfig())
        self._verified: set[tuple[tuple[str, ...], tuple[tuple[str, str], ...]]] = set()
        self._lock = threading.Lock()

    @staticmethod
    def command() -> tuple[str, ...]:
        if getattr(sys, "frozen", False):
            return (sys.executable, MCP_WORKER_SWITCH)
        worker = Path(__file__).with_name("managed_mcp_server_worker.py").resolve()
        return (sys.executable, "-I", str(worker))

    def artifacts(self) -> tuple[McpProgramArtifact, ...]:
        paths = [Path(self.command()[0]).resolve()]
        if not getattr(sys, "frozen", False):
            paths.append(Path(self.command()[-1]))
        return tuple(McpProgramArtifact(path, hashlib.sha256(read_owned_file(path, max_bytes=MAX_PACKAGE_BYTES)).hexdigest())
                     for path in paths)

    def validate_connection_profile(self, connection: McpConnection) -> tuple[str, ...] | None:
        if connection.runtime_profile is None:
            return None
        command = self.command()
        if connection.runtime_profile != MCP_SERVER_PROFILE or connection.cwd is None:
            raise McpSessionBlocked("mcp_server_runtime_pin_mismatch")
        manifest = connection.cwd / MCP_SERVER_MANIFEST
        if (connection.command != (*command, "--manifest", str(manifest))
                or not any(artifact.path == manifest for artifact in connection.artifacts)):
            raise McpSessionBlocked("mcp_server_runtime_pin_mismatch")
        return command

    def assert_available(self, connection: McpConnection, context: _Cancellation) -> None:
        command = self.validate_connection_profile(connection)
        if command is None:
            return
        program_paths = {command[0]} | ({command[-1]} if not getattr(sys, "frozen", False) else set())
        runtime_pins = tuple((str(item.path), item.sha256) for item in connection.artifacts if str(item.path) in program_paths)
        key = (command, runtime_pins)
        with self._lock:
            if key not in self._verified:
                self._preflight(command, connection, context)
                self._verified.add(key)

    def _preflight(self, command: tuple[str, ...], connection: McpConnection, context: _Cancellation) -> None:
        try:
            environment = connection.environment()
            environment["PATH"] = str(Path(command[0]).resolve().parent)
            result = self.runner.run([*command, "--preflight"], cwd=Path(command[0]).resolve().parent,
                timeout_seconds=10, output_limit_bytes=64 * 1024, cancellation_check=context.is_cancelled,
                environment=environment, environment_mode="replace", input_bytes=b"")
            inventory: Mapping[str, Any] = json.loads(result.stdout)
            if (result.outcome != "completed" or result.exit_code != 0 or not isinstance(inventory, dict)
                    or inventory.get("protocol") != MCP_WORKER_PROTOCOL
                    or inventory.get("runtime_profile") != MCP_SERVER_PROFILE or inventory.get("available") is not True
                    or inventory.get("deployment") != ("packaged" if getattr(sys, "frozen", False) else "source")
                    or any(inventory.get("distributions", {}).get(name) != {"version": version, "available": True}
                           for name, version in MCP_RUNTIME_DISTRIBUTIONS.items())):
                raise ValueError("No fixed runtime preflight")
        except (HubRuntimeError, ValueError, TypeError, OSError, AttributeError):
            raise McpSessionBlocked("mcp_server_runtime_preflight_unavailable") from None
