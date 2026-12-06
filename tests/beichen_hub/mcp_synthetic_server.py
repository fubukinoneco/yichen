"""Repository-owned test server using the pinned SDK, never an external download."""
from __future__ import annotations

import os
import sys
from pathlib import Path

import anyio
from mcp.server import MCPServer
from mcp_types import CallToolResult, TextContent, Tool


INPUT_SCHEMA = {"type": "object", "properties": {
    "value": {"type": "integer"}, "mode": {"type": "string"},
    "payload_size": {"type": "integer", "minimum": 0, "maximum": 1048576}},
    "required": ["value"], "additionalProperties": False}
OUTPUT_SCHEMA = {"type": "object", "properties": {
    "value": {"type": "integer"}, "pid": {"type": "integer"}, "calls": {"type": "integer"},
    "secret_inherited": {"type": "boolean"}, "payload": {"type": "string"}},
    "required": ["value", "pid", "calls", "secret_inherited", "payload"], "additionalProperties": False}


class SyntheticServer(MCPServer):
    def __init__(self) -> None:
        super().__init__(name="Beichen synthetic MCP", version="1")
        self.calls = 0

    async def list_tools(self) -> list[Tool]:
        schema = INPUT_SCHEMA if "--drift" not in sys.argv else {"type": "object"}
        return [Tool(name="bounded_tool", input_schema=schema, output_schema=OUTPUT_SCHEMA)]

    async def call_tool(self, name, arguments, context=None) -> CallToolResult:
        self.calls += 1
        with Path("calls.log").open("ab") as stream:
            stream.write(b"call\n")
        mode = arguments.get("mode", "echo")
        if mode == "wait":
            await anyio.sleep(60)
        elif mode == "stderr":
            os.write(2, b"x" * (128 * 1024))
        elif mode == "disconnect":
            os._exit(7)
        value = arguments["value"] + 1 if mode != "invalid_schema" else "not-an-integer"
        # SDK stdio diverts fd 1 to stderr; serialize this oversized frame on the real protocol wire.
        payload_size = 1024 * 1024 if mode == "stdout" else arguments.get("payload_size", 0)
        data = {"value": value, "pid": os.getpid(), "calls": self.calls,
            "secret_inherited": any(key in os.environ for key in (
                "YICHEN_SIDECAR_SESSION_TOKEN", "PGPASSWORD", "OPENAI_API_KEY")),
            "payload": "x" * payload_size}
        return CallToolResult(content=[TextContent(type="text", text="Synthetic actual call result")],
            structured_content=data, is_error=mode == "error",
            _meta={"synthetic": True, "parent_pid": os.getppid()})


if __name__ == "__main__":
    SyntheticServer().run(transport="stdio")
