"""Fixed stdio MCP factory worker; declared code remains process.control code."""
from __future__ import annotations

import contextlib
import hashlib
import importlib
import importlib.metadata
import json
import os
import sys
from pathlib import Path
from typing import Any


MCP_WORKER_SWITCH = "--managed-mcp-worker"
MCP_WORKER_MANIFEST_PIN_ARG = "--manifest-sha256"
MCP_WORKER_PROTOCOL = "beichen.managed-mcp-server.v1"
MCP_SERVER_PROFILE = "managed_python_factory_stdio_v1"
MCP_SERVER_MANIFEST = "managed_mcp_server.json"
MCP_RUNTIME_DISTRIBUTIONS = {"mcp": "2.3.0", "mcp-types": "2.3.0", "httpx2": "2.13.1"}
MCP_SERVER_IMPORTS = ("__future__", "anyio", "mcp", "mcp.server", "mcp_types", "pydantic")


def _trusted_imports() -> tuple[Any, Any, Any, Any]:
    if not __package__:
        sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
    from core.beichen_hub.sequence_protocol.managed_script_worker import (
        BUNDLED_IMPORTS, _DeclaredSourceImporter, declared_source_layout,
    )
    from core.beichen_hub.sequence_protocol.package_archive import (
        MAX_PACKAGE_BYTES, material_path, read_owned_file,
    )

    return BUNDLED_IMPORTS, _DeclaredSourceImporter, declared_source_layout, (
        MAX_PACKAGE_BYTES, material_path, read_owned_file)


def runtime_inventory() -> dict[str, Any]:
    distributions: dict[str, dict[str, Any]] = {}
    for name, expected in MCP_RUNTIME_DISTRIBUTIONS.items():
        try:
            actual = importlib.metadata.version(name)
        except importlib.metadata.PackageNotFoundError:
            actual = None
        distributions[name] = {"version": actual, "available": actual == expected}
    modules: dict[str, dict[str, Any]] = {}
    bundled, _, _, _ = _trusted_imports()
    for name in (*bundled, *MCP_SERVER_IMPORTS):
        try:
            importlib.import_module(name)
        except (ImportError, OSError, ValueError, AttributeError) as exc:
            modules[name] = {"available": False, "reason": type(exc).__name__}
        else:
            modules[name] = {"available": True}
    try:
        from core.beichen_hub.sequence_protocol.managed_mcp_transport import McpSdkShim
        from mcp.server import MCPServer

        McpSdkShim.load()
        interface_available = callable(MCPServer.run)
    except (ImportError, OSError, ValueError, AttributeError):
        interface_available = False
    return {"protocol": MCP_WORKER_PROTOCOL, "runtime_profile": MCP_SERVER_PROFILE,
            "deployment": "packaged" if getattr(sys, "frozen", False) else "source",
            "distributions": distributions, "modules": modules,
            "available": interface_available and all(item["available"] for item in distributions.values())}


def run_server(manifest_path: Path, expected_manifest_sha256: str) -> int:
    if not manifest_path.is_absolute() or manifest_path.name != MCP_SERVER_MANIFEST:
        raise ValueError("mcp_server_manifest_invalid")
    bundled, importer_type, source_layout, archive = _trusted_imports()
    max_bytes, normalize_path, read_file = archive
    manifest_bytes = read_file(manifest_path, max_bytes=64 * 1024)
    manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
    if manifest_sha256 != expected_manifest_sha256:
        raise ValueError("mcp_server_manifest_pin_mismatch")
    packet = json.loads(manifest_bytes)
    if (not isinstance(packet, dict) or set(packet) != {
            "protocol", "runtime_profile", "server_name", "server_version", "material_path", "factory", "members"}
            or packet["protocol"] != MCP_WORKER_PROTOCOL or packet["runtime_profile"] != MCP_SERVER_PROFILE):
        raise ValueError("mcp_server_manifest_invalid")
    inventory = runtime_inventory()
    if not inventory["available"]:
        raise ValueError("mcp_server_runtime_dependency_unavailable")
    # The process launcher may use the executable directory. Factory code and
    # relative material reads belong to the verified manifest's owner directory.
    owner_cwd = manifest_path.parent
    if Path.cwd() != owner_cwd:
        os.chdir(owner_cwd)
    if Path.cwd().resolve(strict=True) != owner_cwd:
        raise ValueError("mcp_server_working_directory_invalid")
    members = packet["members"]
    if not isinstance(members, list) or not 0 < len(members) <= 256:
        raise ValueError("mcp_server_material_budget")
    total, sources, paths = 0, {}, []
    for member in members:
        if not isinstance(member, dict) or set(member) != {"path", "sha256"}:
            raise ValueError("mcp_server_material_pin_invalid")
        path = normalize_path(member["path"])
        if not path.startswith("materials/") or path in paths:
            raise ValueError("mcp_server_material_pin_invalid")
        data = read_file(manifest_path.parent / path, max_bytes=max_bytes - total)
        total += len(data)
        if hashlib.sha256(data).hexdigest() != member["sha256"]:
            raise ValueError("mcp_server_material_pin_mismatch")
        paths.append(path)
        if path.endswith(".py"):
            sources[path] = data
    if paths != sorted(paths):
        raise ValueError("mcp_server_material_order_invalid")
    layout, imports = source_layout(sources, packet["material_path"], packet["factory"])
    for name in imports:
        if (name.split(".")[0] not in {item.split(".")[0] for item in (*bundled, *MCP_SERVER_IMPORTS)}
                or not inventory["modules"].get(name, {}).get("available", False)):
            # A real installed submodule may be declared beneath a carried runtime root.
            if (name.split(".")[0] not in {item.split(".")[0] for item in (*bundled, *MCP_SERVER_IMPORTS)}
                    or importlib.util.find_spec(name) is None):
                raise ValueError("mcp_server_declared_dependency_unavailable")
    finder = importer_type(sources, layout, manifest_sha256)
    if any(name.split(".")[0] in finder.local_roots for name in sys.modules):
        raise ValueError("mcp_server_local_module_conflict")
    entry = next(name for name, (path, _) in layout.items() if path == packet["material_path"])
    sys.meta_path.insert(0, finder)
    try:
        # Factory diagnostics must not corrupt the SDK's stdio protocol.
        with contextlib.redirect_stdout(sys.stderr):
            module = importlib.import_module(entry)
            server = getattr(module, packet["factory"])(
                {"server_name": packet["server_name"], "server_version": packet["server_version"]})
            from mcp.server import MCPServer

            if not isinstance(server, MCPServer):
                raise ValueError("mcp_server_factory_type_invalid")
        server.run(transport="stdio")
    finally:
        sys.meta_path.remove(finder)
        for name in tuple(sys.modules):
            if name.split(".")[0] in finder.local_roots:
                sys.modules.pop(name, None)
    return 0


def main(arguments: list[str] | None = None) -> int:
    arguments = list(sys.argv[1:] if arguments is None else arguments)
    try:
        if arguments == ["--preflight"]:
            result = runtime_inventory()
            sys.stdout.write(json.dumps(result, allow_nan=False, sort_keys=True, separators=(",", ":")) + "\n")
            return 0 if result["available"] else 2
        if len(arguments) != 4 or arguments[0] != "--manifest" or arguments[2] != MCP_WORKER_MANIFEST_PIN_ARG:
            raise ValueError("mcp_server_worker_arguments_invalid")
        return run_server(Path(arguments[1]), arguments[3])
    except (ValueError, TypeError, OSError, ImportError, AttributeError) as exc:
        # No paths, environment, source text or secret-bearing exception strings leave this boundary.
        sys.stderr.write(json.dumps({"protocol": MCP_WORKER_PROTOCOL, "status": "failed",
                                    "exception_type": type(exc).__name__}) + "\n")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
