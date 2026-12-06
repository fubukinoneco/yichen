"""Focused gate for the pinned sidecar environment; no application startup."""

import importlib
from importlib.util import find_spec, module_from_spec, spec_from_file_location
from pathlib import Path
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
helper_spec = spec_from_file_location(
    "yichen_pyinstaller_mcp_sdk", ROOT / "tools/sidecar/pyinstaller_mcp_sdk.py"
)
if helper_spec is None or helper_spec.loader is None:
    raise RuntimeError("Unable to load the actual MCP SDK collector")
collector = module_from_spec(helper_spec)
helper_spec.loader.exec_module(collector)


class SidecarMcpCollectionTests(unittest.TestCase):
    def test_filter_excludes_only_proven_unused_optional_modules(self):
        for name in (
            "mcp.cli", "mcp.cli.cli", "mcp.cli.claude", "httpx2._main",
            "httpx2.websockets", "httpx2.websockets._api", "httpx2.websockets._transport",
        ):
            self.assertFalse(collector.is_mcp_runtime_module(name), name)
        for name in (
            "mcp", "mcp.client", "mcp.client.stdio", "mcp.client.streamable_http",
            "mcp.client.__main__", "mcp.client.sse", "mcp.server", "mcp.server.stdio",
            "mcp.server.streamable_http", "mcp.server.__main__", "mcp.server.mcpserver",
            "mcp.server.lowlevel", "mcp.shared.message",
            "mcp.cli_helpers", "httpx2._main_helpers", "httpx2._client", "httpcore2",
            "httpx2._sse", "httpx2.websockets_helpers", "httpcore2._async.http11",
            "httpcore2._async.http2", "httpcore2._async.socks_proxy", "httpcore2._backends.trio",
            "mcp_types", "truststore", "websockets", "websockets.asyncio.client",
        ):
            self.assertTrue(collector.is_mcp_runtime_module(name), name)

    def test_non_cli_collection_errors_are_not_suppressed(self):
        with patch.object(collector, "collect_all", side_effect=RuntimeError("required SDK import failed")) as collect:
            with self.assertRaisesRegex(RuntimeError, "required SDK import failed"):
                collector.collect_mcp_sdk()
            collect.assert_called_once_with(
                "mcp", filter_submodules=collector.is_mcp_runtime_module, on_error="raise"
            )

    def test_real_collection_and_required_runtime_imports_without_optional_extras(self):
        self.assertIsNone(find_spec("typer"), "Run this gate in the unchanged pinned sidecar venv")
        self.assertIsNone(find_spec("wsproto"), "Do not install unused HTTPX WebSocket extras for collection")
        datas, _, hiddenimports = collector.collect_mcp_sdk()
        collected = set(hiddenimports)
        required = {
            "mcp", "mcp.client", "mcp.client.stdio", "mcp.client.streamable_http",
            "mcp.client.__main__", "mcp.client.sse", "mcp.server", "mcp.server.stdio",
            "mcp.server.streamable_http", "mcp.server.__main__", "mcp.server.mcpserver",
            "mcp.server.lowlevel", "mcp.server.auth", "mcp.client.auth", "mcp.shared.message",
            "mcp_types", "httpx2", "httpx2._client", "httpx2._sse", "httpcore2",
            "httpcore2._async.http11", "httpcore2._backends.anyio", "truststore",
        }
        self.assertTrue(required <= collected, sorted(required - collected))
        self.assertTrue(all(collector.is_mcp_runtime_module(name) for name in collected))
        self.assertTrue(datas, "Original SDK data and metadata collection must remain present")
        for module_name, symbols in (
            ("mcp", ("Client",)),
            ("mcp.server", ("MCPServer",)),
            ("mcp.client.stdio", ("_create_platform_compatible_process", "_stop_server_process")),
            ("mcp.client.streamable_http", ("streamable_http_client",)),
            ("mcp.client.sse", ("sse_client",)),
            ("mcp.server.stdio", ("stdio_server",)),
            ("mcp.shared.message", ("SessionMessage",)),
            ("httpx2", ("Client", "AsyncClient")),
        ):
            module = importlib.import_module(module_name)
            for symbol in symbols:
                self.assertTrue(callable(getattr(module, symbol)), f"{module_name}.{symbol}")
        importlib.import_module("mcp_types")
        self.assertIsNone(find_spec("typer"), "The collector must not install CLI dependencies")
        self.assertIsNone(find_spec("wsproto"), "The collector must not install WebSocket dependencies")


if __name__ == "__main__":
    unittest.main()
