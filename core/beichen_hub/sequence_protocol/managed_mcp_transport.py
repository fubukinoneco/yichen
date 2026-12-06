"""Finite pipe observation around the exact SDK's spawn and shutdown owners."""
from __future__ import annotations

import hashlib
import importlib.metadata
import subprocess
import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager, suppress
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .managed_mcp_contracts import MCP_HTTPX_VERSION, MCP_SDK_VERSION, McpConnection
from .managed_mcp_server_worker import MCP_SERVER_MANIFEST, MCP_SERVER_PROFILE, MCP_WORKER_MANIFEST_PIN_ARG


class McpTransportLimit(ValueError):
    pass


@dataclass(slots=True)
class McpTransportObservation:
    opened: bool = False
    closed: bool = False
    process_id: int | None = None
    exit_code: int | None = None
    process_exit_verified: bool = False
    protocol_bytes: int = 0
    diagnostic_bytes: int = 0
    request_bytes: int = 0
    reason_code: str | None = None
    diagnostic_hash: Any = field(default_factory=hashlib.sha256, repr=False)

    def receipt(self) -> dict[str, Any]:
        return {"opened": self.opened, "closed": self.closed, "process_id": self.process_id,
                "exit_code": self.exit_code, "process_exit_verified": self.process_exit_verified,
                "protocol_bytes": self.protocol_bytes, "diagnostic_bytes": self.diagnostic_bytes,
                "request_bytes": self.request_bytes, "diagnostic_sha256": self.diagnostic_hash.hexdigest(),
                "reason_code": self.reason_code, "process_tree_exit_verified": False}


@dataclass(frozen=True, slots=True)
class McpSdkShim:
    Client: Any
    types: Any
    SessionMessage: Any
    spawn: Any
    stop: Any
    http_transport: Any
    httpx: Any

    @classmethod
    def load(cls) -> "McpSdkShim":
        # All private SDK imports are confined here and locked to their inspected tag.
        for name, version in (("mcp", MCP_SDK_VERSION), ("mcp-types", MCP_SDK_VERSION), ("httpx2", MCP_HTTPX_VERSION)):
            if importlib.metadata.version(name) != version:
                raise ValueError("The exact MCP SDK dependency pin is unavailable")
        import httpx2
        import mcp_types
        from mcp import Client
        from mcp.client.stdio import _create_platform_compatible_process, _stop_server_process
        from mcp.client.streamable_http import streamable_http_client
        from mcp.shared.message import SessionMessage

        return cls(Client, mcp_types, SessionMessage, _create_platform_compatible_process,
                   _stop_server_process, streamable_http_client, httpx2)

    @staticmethod
    def stderr_stream(process: Any) -> Any:
        stream = getattr(process, "stderr", None)
        if stream is None and getattr(process, "popen", None) is not None:
            from anyio.streams.file import FileReadStream

            if process.popen.stderr is not None:
                stream = FileReadStream(process.popen.stderr)
        if stream is None:
            raise ValueError("The pinned SDK process has no observable diagnostic pipe")
        return stream


@asynccontextmanager
async def bounded_stdio_transport(
    sdk: McpSdkShim, connection: McpConnection, observed: McpTransportObservation,
) -> AsyncIterator[Any]:
    import anyio

    send_read, read = anyio.create_memory_object_stream[Any](0)
    write, receive_write = anyio.create_memory_object_stream[Any](0)
    process = None
    stderr = None
    shutdown_attempted = False
    try:
        launch_cwd = connection.cwd
        launch_args = list(connection.command[1:])
        if connection.runtime_profile == MCP_SERVER_PROFILE:
            if launch_cwd is None:
                raise ValueError("mcp_server_runtime_pin_mismatch")
            manifest_path = launch_cwd / MCP_SERVER_MANIFEST
            pins = [artifact.sha256 for artifact in connection.artifacts if artifact.path == manifest_path]
            if len(pins) != 1:
                raise ValueError("mcp_server_runtime_pin_mismatch")
            # Pass the accepted pin, not a fresh read or a change to the binding.
            launch_args.extend((MCP_WORKER_MANIFEST_PIN_ARG, pins[0]))
            if sys.platform == "win32":
                # CreateProcess cannot take a deep owner directory. The fixed worker
                # enters that directory after verifying its absolute manifest.
                launch_cwd = Path(connection.command[0]).parent
        process = await sdk.spawn(command=connection.command[0], args=launch_args,
                                  env=connection.environment(), errlog=subprocess.PIPE, cwd=launch_cwd)
        observed.opened, observed.process_id = True, process.pid
        stderr = sdk.stderr_stream(process)
        if process.stdout is None or process.stdin is None:
            raise ValueError("The pinned SDK process has no protocol pipes")

        def accept_bytes(size: int, *, diagnostic: bool) -> None:
            if diagnostic:
                observed.diagnostic_bytes += size
            else:
                observed.protocol_bytes += size
            if (observed.protocol_bytes + observed.diagnostic_bytes > connection.session_limit_bytes
                    or observed.diagnostic_bytes > connection.diagnostic_limit_bytes):
                observed.reason_code = "mcp_session_output_limit"
                raise McpTransportLimit("MCP session output budget exceeded")

        async def read_stdout() -> None:
            buffer = bytearray()
            try:
                async with send_read:
                    while True:
                        chunk = await process.stdout.receive(8192)
                        accept_bytes(len(chunk), diagnostic=False)
                        buffer.extend(chunk)
                        while (newline := buffer.find(b"\n")) != -1:
                            if newline > connection.frame_limit_bytes:
                                observed.reason_code = "mcp_frame_limit"
                                raise McpTransportLimit("MCP frame budget exceeded")
                            line = bytes(buffer[:newline])
                            del buffer[:newline + 1]
                            message = sdk.types.jsonrpc_message_adapter.validate_json(line, by_name=False)
                            await send_read.send(sdk.SessionMessage(message))
                        if len(buffer) > connection.frame_limit_bytes:
                            observed.reason_code = "mcp_frame_limit"
                            raise McpTransportLimit("MCP frame budget exceeded")
            except anyio.EndOfStream:
                if buffer:
                    observed.reason_code = "mcp_truncated_frame"
            except (anyio.ClosedResourceError, anyio.BrokenResourceError):
                pass
            except (ValueError, OSError):
                observed.reason_code = observed.reason_code or "mcp_protocol_stream_invalid"
                send_read.close()

        async def read_stderr() -> None:
            try:
                while True:
                    chunk = await stderr.receive(8192)
                    accept_bytes(len(chunk), diagnostic=True)
                    observed.diagnostic_hash.update(chunk)
            except (anyio.EndOfStream, anyio.ClosedResourceError, anyio.BrokenResourceError):
                pass
            except (ValueError, OSError):
                observed.reason_code = observed.reason_code or "mcp_diagnostic_stream_failed"
                send_read.close()

        async def write_stdin() -> None:
            try:
                async with receive_write:
                    async for message in receive_write:
                        packet = (message.message.model_dump_json(by_alias=True, exclude_unset=True) + "\n").encode("utf-8")
                        observed.request_bytes += len(packet)
                        if len(packet) > connection.frame_limit_bytes or observed.request_bytes > connection.session_limit_bytes:
                            observed.reason_code = "mcp_request_limit"
                            raise McpTransportLimit("MCP request byte budget exceeded")
                        await process.stdin.send(packet)
            except (anyio.ClosedResourceError, anyio.BrokenResourceError, OSError, ValueError):
                send_read.close()

        async with anyio.create_task_group() as group:
            group.start_soon(read_stdout)
            group.start_soon(read_stderr)
            group.start_soon(write_stdin)
            try:
                yield read, write
            finally:
                read.close()
                write.close()
                with anyio.CancelScope(shield=True):
                    shutdown_attempted = True
                    await sdk.stop(process)
                    observed.exit_code = process.returncode
                    observed.process_exit_verified = process.returncode is not None
                    with suppress(OSError, anyio.ClosedResourceError, anyio.BrokenResourceError):
                        await stderr.aclose()
                    observed.closed = observed.process_exit_verified
                group.cancel_scope.cancel()
    finally:
        # This also covers an interface failure after a successful spawn, before the pipe group entered.
        if process is not None and not shutdown_attempted:
            with anyio.CancelScope(shield=True):
                with suppress(Exception):
                    await sdk.stop(process)
                observed.exit_code = process.returncode
                observed.process_exit_verified = process.returncode is not None
                observed.closed = observed.process_exit_verified
        if stderr is not None:
            with anyio.CancelScope(shield=True):
                with suppress(OSError, anyio.ClosedResourceError, anyio.BrokenResourceError):
                    await stderr.aclose()
        for stream in (send_read, read, write, receive_write):
            stream.close()


def bounded_http_transport(sdk: McpSdkShim, connection: McpConnection, observed: McpTransportObservation) -> Any:
    httpx = sdk.httpx

    class BoundedStream(httpx.AsyncByteStream):
        def __init__(self, stream: Any) -> None:
            self.stream = stream

        async def __aiter__(self) -> AsyncIterator[bytes]:
            async for chunk in self.stream:
                observed.protocol_bytes += len(chunk)
                if observed.protocol_bytes > connection.session_limit_bytes:
                    observed.reason_code = "mcp_session_output_limit"
                    raise McpTransportLimit("MCP HTTP response budget exceeded")
                yield chunk

        async def aclose(self) -> None:
            await self.stream.aclose()

    class BoundedTransport(httpx.AsyncBaseTransport):
        def __init__(self) -> None:
            self.inner = httpx.AsyncHTTPTransport(verify=True, trust_env=False, retries=0)

        async def handle_async_request(self, request: Any) -> Any:
            response = await self.inner.handle_async_request(request)
            if response.headers.get("content-encoding", "identity").lower() != "identity":
                await response.aclose()
                observed.reason_code = "mcp_compressed_response_unsupported"
                raise McpTransportLimit("Compressed MCP responses have no verified decoded byte bound")
            response.stream = BoundedStream(response.stream)
            return response

        async def aclose(self) -> None:
            await self.inner.aclose()

    return BoundedTransport()
