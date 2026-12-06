"""One bounded, single-call MCP SDK session without pools or automatic replay."""
from __future__ import annotations

import hashlib
import importlib.metadata
import time
from collections.abc import Callable
from contextlib import AsyncExitStack
from dataclasses import dataclass
from typing import Any

from .managed_mcp_contracts import (
    MAX_MCP_ARGUMENT_BYTES, MAX_MCP_RESULT_BYTES, AcceptedMcpTool, bounded_json_object,
)
from .managed_mcp_transport import (
    McpSdkShim, McpTransportObservation, bounded_http_transport, bounded_stdio_transport,
)
from .package_archive import MAX_PACKAGE_BYTES, read_owned_file
from ..contracts import canonical_json_hash


class McpSessionBlocked(ValueError):
    def __init__(self, reason_code: str) -> None:
        self.reason_code = reason_code
        super().__init__(reason_code)


@dataclass(frozen=True, slots=True)
class McpClientOutcome:
    reason_code: str
    call_started: bool
    result: dict[str, Any] | None
    receipt: dict[str, Any]


class ManagedMcpClient:
    def availability_issue(self) -> str | None:
        try:
            McpSdkShim.load()
        except importlib.metadata.PackageNotFoundError:
            return "mcp_sdk_dependency_unavailable"
        except (ImportError, ValueError, AttributeError):
            return "mcp_sdk_exact_interface_unavailable"
        return None

    def call(
        self, tool: AcceptedMcpTool, arguments: dict[str, Any], *,
        cancellation_check: Callable[[], bool], before_connect: Callable[[], None],
        before_call: Callable[[], None],
        discover_only: bool = False,
    ) -> McpClientOutcome:
        import anyio

        async def invoke() -> McpClientOutcome:
            return await self.call_async(tool, arguments, cancellation_check=cancellation_check,
                                         before_connect=before_connect, before_call=before_call, discover_only=discover_only)

        return anyio.run(invoke)

    async def call_async(
        self, tool: AcceptedMcpTool, arguments: dict[str, Any], *,
        cancellation_check: Callable[[], bool], before_connect: Callable[[], None],
        before_call: Callable[[], None],
        discover_only: bool = False,
    ) -> McpClientOutcome:
        import anyio

        started = time.monotonic()
        observation = McpTransportObservation()
        receipt: dict[str, Any] = {"sdk_version": "2.3.0", "pin": tool.public_pin(),
                                   "initialization_observed": False, "call_started": False,
                                   "call_count": 0, "automatic_replay": False}
        result: dict[str, Any] | None = None
        reason = "mcp_connection_failed"
        abort_reason: str | None = None

        async def cancellation_watch(scope: Any) -> None:
            nonlocal abort_reason
            while True:
                if cancellation_check():
                    abort_reason = "mcp_cancelled"
                    scope.cancel()
                    return
                await anyio.sleep(0.025)

        try:
            sdk = McpSdkShim.load()
            arguments = bounded_json_object(arguments, MAX_MCP_ARGUMENT_BYTES)
            if tool.connection.credential_binding_required:
                raise McpSessionBlocked("mcp_credential_adapter_unavailable")
            if cancellation_check():
                raise McpSessionBlocked("mcp_cancelled_before_connect")
            with anyio.move_on_after(tool.connection.timeout_seconds) as deadline:
                async with anyio.create_task_group() as cancellation_group:
                    cancellation_group.start_soon(cancellation_watch, cancellation_group.cancel_scope)
                    try:
                        async with AsyncExitStack() as stack:
                            connection = tool.connection
                            if connection.transport == "stdio":
                                for artifact in connection.artifacts:
                                    if hashlib.sha256(read_owned_file(artifact.path, max_bytes=MAX_PACKAGE_BYTES)).hexdigest() != artifact.sha256:
                                        raise McpSessionBlocked("mcp_program_pin_mismatch")
                                if connection.cwd is None or not connection.cwd.is_dir():
                                    raise McpSessionBlocked("mcp_program_cwd_unavailable")
                                transport = bounded_stdio_transport(sdk, connection, observation)
                            else:
                                http = await stack.enter_async_context(sdk.httpx.AsyncClient(
                                    transport=bounded_http_transport(sdk, connection, observation),
                                    timeout=sdk.httpx.Timeout(min(5.0, connection.timeout_seconds), read=connection.timeout_seconds),
                                    trust_env=False, headers={"Accept-Encoding": "identity"}, follow_redirects=False,
                                ))
                                transport = sdk.http_transport(connection.endpoint, http_client=http,
                                    max_sse_event_size=connection.frame_limit_bytes, terminate_on_close=True)
                            before_connect()
                            if connection.transport == "streamable_http":
                                observation.opened = True
                            async with sdk.Client(transport, read_timeout_seconds=connection.timeout_seconds,
                                                  cache=None, mode="auto") as client:
                                receipt.update({"initialization_observed": True, "protocol_version": client.protocol_version,
                                                "server_info": bounded_json_object(client.server_info.model_dump(mode="json", by_alias=True), 16384)
                                                if client.server_info is not None else None})
                                if (client.server_info is None or client.server_info.name != connection.server_name
                                        or client.server_info.version != connection.server_version):
                                    raise McpSessionBlocked("mcp_server_pin_mismatch")
                                matched = None
                                cursor = None
                                cursors: set[str] = set()
                                tools_seen: set[str] = set()
                                for _ in range(8):
                                    page = await client.list_tools(cursor=cursor, cache_mode="bypass")
                                    bounded_json_object(page.model_dump(mode="json", by_alias=True, exclude_unset=True),
                                                        connection.frame_limit_bytes)
                                    for entry in page.tools:
                                        if entry.name in tools_seen or len(tools_seen) >= 256:
                                            raise McpSessionBlocked("mcp_tool_listing_invalid")
                                        tools_seen.add(entry.name)
                                        if entry.name == tool.tool_name:
                                            matched = {"name": entry.name, "inputSchema": entry.input_schema,
                                                       "outputSchema": entry.output_schema}
                                    if page.next_cursor is None:
                                        break
                                    if page.next_cursor in cursors:
                                        raise McpSessionBlocked("mcp_tool_pagination_invalid")
                                    cursors.add(page.next_cursor)
                                    cursor = page.next_cursor
                                else:
                                    raise McpSessionBlocked("mcp_tool_listing_limit")
                                receipt["listed_tool_count"] = len(tools_seen)
                                if matched is None:
                                    raise McpSessionBlocked("mcp_tool_unavailable")
                                receipt["observed_descriptor_hash"] = canonical_json_hash(matched)
                                receipt["observed_descriptor"] = bounded_json_object(matched, 160 * 1024)
                                if canonical_json_hash(matched) != canonical_json_hash(tool.descriptor_pin()):
                                    raise McpSessionBlocked("mcp_tool_schema_pin_mismatch")
                                if discover_only:
                                    reason = "mcp_discovery_completed"
                                else:
                                    before_call()
                                    if cancellation_check():
                                        raise McpSessionBlocked("mcp_cancelled_before_call")
                                    receipt.update({"call_started": True, "call_count": 1})
                                    # Public typed request keeps malformed business-schema responses as evidence,
                                    # without Client's automatic HeaderMismatch/input-required replay.
                                    raw = await client.session.send_request(sdk.types.CallToolRequest(
                                        params=sdk.types.CallToolRequestParams(name=tool.tool_name, arguments=arguments)),
                                        sdk.types.CallToolResult, request_read_timeout_seconds=connection.timeout_seconds)
                                    result = bounded_json_object(raw.model_dump(mode="json", by_alias=True, exclude_unset=True),
                                                                 MAX_MCP_RESULT_BYTES)
                                    result["isError"] = bool(raw.is_error)
                                    receipt["raw_result"] = result
                                    receipt["result_hash"] = canonical_json_hash(result)
                                    reason = "mcp_tool_error" if raw.is_error else "mcp_call_returned"
                            if connection.transport == "streamable_http":
                                observation.closed = True
                    finally:
                        cancellation_group.cancel_scope.cancel()
            if deadline.cancelled_caught:
                reason = "mcp_timeout"
            elif abort_reason:
                reason = abort_reason
        except McpSessionBlocked as exc:
            reason = exc.reason_code
        except Exception as exc:
            if isinstance(exc, BaseExceptionGroup):
                leaves = _exception_leaves(exc)
                blocked = next((item for item in leaves if isinstance(item, McpSessionBlocked)), None)
                if blocked is not None:
                    reason = blocked.reason_code
                else:
                    reason = "mcp_call_failed" if receipt["call_started"] else "mcp_connection_failed"
            else:
                reason = "mcp_call_failed" if receipt["call_started"] else "mcp_connection_failed"
            receipt["exception_type"] = type(exc).__name__
        if observation.reason_code:
            reason = observation.reason_code
        if tool.connection.transport == "stdio" and observation.opened and not observation.process_exit_verified:
            reason = "mcp_process_exit_unconfirmed"
        receipt.update({"reason_code": reason, "transport": observation.receipt(),
                        "duration_seconds": time.monotonic() - started})
        return McpClientOutcome(reason, bool(receipt["call_started"]), result, receipt)


def _exception_leaves(group: BaseExceptionGroup) -> list[BaseException]:
    result: list[BaseException] = []
    for item in group.exceptions:
        result.extend(_exception_leaves(item) if isinstance(item, BaseExceptionGroup) else [item])
    return result
