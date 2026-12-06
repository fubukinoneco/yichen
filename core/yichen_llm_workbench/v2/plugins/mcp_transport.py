"""Bounded, one-shot MCP connections for explicitly approved plugin services."""

from __future__ import annotations

import hashlib
import ipaddress
import os
import subprocess
from contextlib import ExitStack, asynccontextmanager, contextmanager, suppress
from dataclasses import dataclass
from importlib.metadata import PackageNotFoundError, version
from pathlib import Path
import re
import socket
import stat
from tempfile import TemporaryDirectory
from threading import BoundedSemaphore
from urllib.parse import unquote, urlsplit, urlunsplit

from jsonschema import Draft202012Validator, SchemaError
from pydantic import BaseModel, ConfigDict, Field, JsonValue, field_validator

from ..contracts import canonical_json_bytes, canonical_sha256
from ..store.store import _PinnedDirectoryAuthority, _open_windows_regular_file


MAX_MCP_WIRE_BYTES = 256 * 1024
MAX_MCP_ARGUMENT_BYTES = 16 * 1024
MAX_MCP_RESULT_BYTES = 32 * 1024
MAX_MCP_TOOLS = 32
_MAX_SCHEMA_BYTES = 8 * 1024
_MAX_PROGRAM_BYTES = 128 * 1024 * 1024
_MAX_HTTP_BYTES = 4 * MAX_MCP_WIRE_BYTES
_NAME = re.compile(r"[A-Za-z0-9_.-]{1,96}\Z", re.ASCII)
_HOST = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\Z", re.ASCII)
_POSIX_ELF_MAGIC = b"\x7fELF"
_DNS_SLOTS = BoundedSemaphore(2)
_LAN = tuple(ipaddress.ip_network(value) for value in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7"))


class MCPServiceError(RuntimeError):
    def __init__(self, code: str):
        super().__init__(code)
        self.code = code


def _json_bound(value, *, maximum: int) -> bytes:
    nodes = 0
    pending = [(value, 0)]
    while pending:
        item, depth = pending.pop()
        nodes += 1
        if depth > 16 or nodes > 4096:
            raise MCPServiceError("plugin_mcp_payload_limit")
        if isinstance(item, dict):
            pending.extend((child, depth + 1) for child in item.values())
        elif isinstance(item, (tuple, list)):
            pending.extend((child, depth + 1) for child in item)
    raw = canonical_json_bytes(value)
    if len(raw) > maximum:
        raise MCPServiceError("plugin_mcp_payload_limit")
    return raw


def _schema(value: dict) -> dict:
    _json_bound(value, maximum=_MAX_SCHEMA_BYTES)
    if value.get("type") != "object":
        raise ValueError("MCP tools must use an object schema")
    # No reference retrieval, custom dialect, or argument-to-header side channel.
    pending = [value]
    while pending:
        item = pending.pop()
        if isinstance(item, dict):
            if any(key in item for key in ("$id", "$ref", "$dynamicRef", "$recursiveRef", "x-mcp-header", "pattern", "patternProperties")):
                raise ValueError("unsupported MCP tool schema keyword")
            if item.get("$schema", "https://json-schema.org/draft/2020-12/schema") != "https://json-schema.org/draft/2020-12/schema":
                raise ValueError("unsupported MCP tool schema dialect")
            pending.extend(item.values())
        elif isinstance(item, list):
            pending.extend(item)
    try:
        Draft202012Validator.check_schema(value)
    except SchemaError as error:
        raise ValueError("invalid MCP tool schema") from error
    return value


class DiscoveredMCPTool(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    name: str = Field(pattern=r"^[A-Za-z0-9_.-]{1,96}$")
    description: str = Field(max_length=1024)
    input_schema: dict[str, JsonValue]
    output_schema: dict[str, JsonValue] | None

    @field_validator("input_schema", "output_schema")
    @classmethod
    def schema_is_safe(cls, value):
        return None if value is None else _schema(value)

    @property
    def digest(self) -> str:
        return canonical_sha256(self.model_dump(mode="json"))


@dataclass(frozen=True, slots=True)
class MCPEndpoint:
    url: str
    hostname: str
    port: int
    literal_ip: str | None

    @classmethod
    def parse(cls, value: str) -> MCPEndpoint:
        try:
            if (type(value) is not str or not 1 <= len(value) <= 2048
                    or any(not 33 <= ord(char) <= 126 for char in value)
                    or any(char in value for char in "\\?#")):
                raise ValueError
            url = urlsplit(value)
            host = url.hostname
            decoded_path = unquote(url.path)
            if (not host or len(host) > 253 or url.username is not None or url.password is not None
                    or url.netloc.endswith(":") or url.scheme not in {"https", "http"}
                    or any(segment in {".", ".."} for segment in decoded_path.split("/"))
                    or "\\" in decoded_path or any(ord(char) < 32 for char in decoded_path)):
                raise ValueError
            port = url.port if url.port is not None else (443 if url.scheme == "https" else 80)
            if not 1 <= port <= 65535:
                raise ValueError
            try:
                address = ipaddress.ip_address(host)
            except ValueError:
                if (url.scheme != "https" or host == "localhost" or host.endswith(".localhost")
                        or "." not in host or not any(char.isalpha() for char in host)
                        or any(_HOST.fullmatch(part) is None for part in host.split("."))):
                    raise ValueError from None
                address = None
            else:
                if (address.is_multicast or address.is_unspecified or address.is_link_local
                        or getattr(address, "ipv4_mapped", None) is not None
                        or (not _public_ip(address) and not address.is_loopback
                            and not any(address.version == net.version and address in net for net in _LAN))
                        or (url.scheme == "http" and not address.is_loopback)):
                    raise ValueError
                host = str(address)
            authority = f"[{host}]" if ":" in host else host
            if port != (443 if url.scheme == "https" else 80):
                authority += f":{port}"
            return cls(urlunsplit((url.scheme, authority, url.path or "/", "", "")), host, port,
                       None if address is None else str(address))
        except ValueError:
            raise MCPServiceError("plugin_mcp_endpoint_invalid") from None


def _public_ip(address) -> bool:
    return (address.is_global and not address.is_multicast and not address.is_reserved
            and getattr(address, "ipv4_mapped", None) is None)


def _resolve_public(endpoint: MCPEndpoint) -> str:
    if not _DNS_SLOTS.acquire(blocking=False):
        raise MCPServiceError("plugin_mcp_dns_busy")
    try:
        addresses = {ipaddress.ip_address(row[4][0]) for row in socket.getaddrinfo(
            endpoint.hostname, endpoint.port, type=socket.SOCK_STREAM, proto=socket.IPPROTO_TCP)}
        if not addresses or len(addresses) > 32 or any(not _public_ip(item) for item in addresses):
            raise MCPServiceError("plugin_mcp_endpoint_denied")
        return str(min(addresses, key=lambda item: (item.version, int(item))))
    finally:
        _DNS_SLOTS.release()


@dataclass(frozen=True, slots=True)
class MCPProgram:
    executable: str
    sha256: str
    arguments: tuple[str, ...]


@contextmanager
def _program_file(path: Path, *, pin_spawn=False):
    if (not path.is_absolute() or path.anchor.startswith("\\\\") or ".." in path.parts
            or (os.name == "nt" and path.suffix.lower() != ".exe")):
        raise MCPServiceError("plugin_mcp_program_invalid")
    with _PinnedDirectoryAuthority((path.parent,)) as parent:
        facts = path.lstat()
        if (not stat.S_ISREG(facts.st_mode) or facts.st_nlink != 1
                or getattr(facts, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)):
            raise MCPServiceError("plugin_mcp_program_invalid")
        if os.name == "nt":
            file, _identity = _open_windows_regular_file(path, desired_access=0x80000000, share_mode=1,
                creation_disposition=3, flags_and_attributes=0x00200080,
                descriptor_flags=os.O_RDONLY | os.O_BINARY, mode="rb")
        else:
            if not Path("/proc/self/fd").is_dir():
                raise MCPServiceError("plugin_mcp_program_host_unsupported")
            file = os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb")
        with file:
            opened = os.fstat(file.fileno())
            if (not os.path.samestat(facts, opened) or opened.st_nlink != 1
                    or not 0 < opened.st_size <= _MAX_PROGRAM_BYTES):
                raise MCPServiceError("plugin_mcp_program_invalid")
            magic = file.read(4)
            if not (magic.startswith(b"MZ") if os.name == "nt" else magic == _POSIX_ELF_MAGIC):
                raise MCPServiceError("plugin_mcp_program_invalid")
            file.seek(0)
            digest = hashlib.file_digest(file, "sha256").hexdigest()
            if not os.path.samestat(opened, path.lstat()):
                raise MCPServiceError("plugin_mcp_program_changed")
            parent.verify()
            yield (digest, None if os.name == "nt" or not pin_spawn else file.fileno())


def capture_mcp_program(path: Path, arguments: tuple[str, ...]) -> MCPProgram:
    if (type(arguments) is not tuple or len(arguments) > 16
            or any(type(item) is not str or len(item) > 512 or any(ord(char) < 32 for char in item)
                   for item in arguments)):
        raise MCPServiceError("plugin_mcp_arguments_invalid")
    try:
        with _program_file(path) as (digest, _fd):
            return MCPProgram(str(path), digest, arguments)
    except (OSError, RuntimeError, ValueError) as error:
        if isinstance(error, MCPServiceError):
            raise
        raise MCPServiceError("plugin_mcp_program_invalid") from None


def _child_environment(cwd: str) -> dict[str, str]:
    # No PATH, HOME, proxy, Python, package manager, or application credentials.
    env = {"TMP": cwd, "TEMP": cwd, "TMPDIR": cwd}
    if os.name == "nt" and (system_root := os.environ.get("SystemRoot")):
        env["SystemRoot"] = system_root
    return env


@contextmanager
def _windows_mcp_process(program: MCPProgram, cwd: str, errlog, current):
    import _winapi
    import msvcrt
    from types import SimpleNamespace

    import win32process

    from ...local_deploy.windows_process import WindowsKillOnCloseJob

    with ExitStack() as stack, WindowsKillOnCloseJob() as job:
        handles: set[int] = set()
        stack.callback(lambda: [_winapi.CloseHandle(handle) for handle in handles])

        def pipe():
            pair = _winapi.CreatePipe(None, 0)
            handles.update(pair)
            return pair

        child_in, parent_in = pipe()
        parent_out, child_out = pipe()
        process_handle = _winapi.GetCurrentProcess()
        inherited = []
        for source in (child_in, child_out, msvcrt.get_osfhandle(errlog.fileno())):
            inherited.append(_winapi.DuplicateHandle(process_handle, source, process_handle, 0, True,
                                                     _winapi.DUPLICATE_SAME_ACCESS))
            handles.add(inherited[-1])
        startup = subprocess.STARTUPINFO(dwFlags=_winapi.STARTF_USESTDHANDLES,
            hStdInput=inherited[0], hStdOutput=inherited[1], hStdError=inherited[2],
            lpAttributeList={"handle_list": inherited})
        current()
        handle, thread, _, _ = _winapi.CreateProcess(program.executable,
            subprocess.list2cmdline((program.executable, *program.arguments)), None, None, True,
            subprocess.CREATE_NO_WINDOW | 0x00000004, _child_environment(cwd), cwd, startup)
        handles.update((handle, thread))
        try:
            # The program cannot execute before the job owns it.
            job.assign(SimpleNamespace(_handle=handle))
            current()
            win32process.ResumeThread(thread)
            for inherited_handle in (thread, child_in, child_out, *inherited):
                _winapi.CloseHandle(inherited_handle)
                handles.remove(inherited_handle)

            def file(pipe_handle, mode, flags):
                fd = msvcrt.open_osfhandle(pipe_handle, flags | os.O_BINARY)
                handles.remove(pipe_handle)
                return stack.enter_context(os.fdopen(fd, mode, buffering=0))

            yield file(parent_in, "wb", os.O_WRONLY), file(parent_out, "rb", os.O_RDONLY)
        finally:
            with suppress(OSError):
                if _winapi.GetExitCodeProcess(handle) == _winapi.STILL_ACTIVE:
                    _winapi.TerminateProcess(handle, 1)
            try:
                job.close()
            finally:
                _winapi.WaitForSingleObject(handle, 2000)


@asynccontextmanager
async def _stdio_pipes(program, fd, cwd, current):
    import anyio
    from anyio.streams.file import FileReadStream, FileWriteStream

    with open(os.devnull, "wb") as errlog:
        if os.name == "nt":
            with _windows_mcp_process(program, cwd, errlog, current) as (stdin, stdout):
                yield FileWriteStream(stdin), FileReadStream(stdout)
        else:
            import signal

            from mcp.client.stdio import _stop_server_process

            current()
            process = await anyio.open_process([f"/proc/self/fd/{fd}", *program.arguments], pass_fds=(fd,),
                env=_child_environment(cwd), stderr=errlog, cwd=cwd, start_new_session=True)
            try:
                yield process.stdin, process.stdout
            finally:
                with anyio.CancelScope(shield=True):
                    try:
                        await _stop_server_process(process)
                    finally:
                        with suppress(ProcessLookupError):
                            os.killpg(process.pid, signal.SIGKILL)


@asynccontextmanager
async def _stdio(program: MCPProgram, scratch: Path, current):
    import anyio
    from mcp import types
    from mcp.shared.message import SessionMessage

    current()
    with (_PinnedDirectoryAuthority((scratch,)), _program_file(Path(program.executable), pin_spawn=True) as (digest, fd),
            TemporaryDirectory(prefix="mcp-", dir=scratch) as cwd):
        if digest != program.sha256:
            raise MCPServiceError("plugin_mcp_program_changed")
        inbound, reader = anyio.create_memory_object_stream(0)
        writer, outbound = anyio.create_memory_object_stream(0)
        async with inbound, reader, writer, outbound, anyio.create_task_group() as tasks:
            async with _stdio_pipes(program, fd, cwd, current) as (stdin, stdout):
                async def receive():
                    buffer = b""
                    total = 0
                    async with inbound:
                        while True:
                            try:
                                data = await stdout.receive(8192)
                            except anyio.EndOfStream:
                                return
                            total += len(data)
                            lines = (buffer + data).split(b"\n")
                            buffer = lines.pop()
                            if total > _MAX_HTTP_BYTES or any(len(line) > MAX_MCP_WIRE_BYTES for line in (*lines, buffer)):
                                raise MCPServiceError("plugin_mcp_payload_limit")
                            for line in lines:
                                message = types.jsonrpc_message_adapter.validate_json(line, by_name=False)
                                await inbound.send(SessionMessage(message))

                async def send():
                    async for message in outbound:
                        data = message.message.model_dump_json(by_alias=True, exclude_unset=True).encode("utf-8") + b"\n"
                        if len(data) > MAX_MCP_WIRE_BYTES:
                            raise MCPServiceError("plugin_mcp_payload_limit")
                        await stdin.send(data)

                tasks.start_soon(receive)
                tasks.start_soon(send)
                try:
                    yield reader, writer
                finally:
                    tasks.cancel_scope.cancel()


@asynccontextmanager
async def _http(endpoint: MCPEndpoint, current):
    import anyio
    import httpcore2
    import httpx2
    from httpcore2._backends.anyio import AnyIOBackend
    from mcp.client.streamable_http import streamable_http_client

    expected = httpx2.URL(endpoint.url)
    current()
    address = endpoint.literal_ip or await anyio.to_thread.run_sync(_resolve_public, endpoint, abandon_on_cancel=True)
    current()

    class PinnedNetwork(AnyIOBackend):
        async def connect_tcp(self, host, port, timeout=None, local_address=None, socket_options=None):
            if (host, port) != (endpoint.hostname, endpoint.port):
                raise httpcore2.ConnectError("MCP route changed")
            current()
            return await super().connect_tcp(address, port, timeout, None, socket_options)

    class BoundedStream(httpx2.AsyncByteStream):
        def __init__(self, stream):
            self.stream = stream

        async def __aiter__(self):
            async for chunk in self.stream:
                nonlocal remaining
                remaining -= len(chunk)
                if remaining < 0:
                    raise httpx2.TransportError("MCP reply size exceeded")
                yield chunk

        async def aclose(self):
            await self.stream.aclose()

    remaining = _MAX_HTTP_BYTES

    class ExactHTTP(httpx2.AsyncHTTPTransport):
        def __init__(self):
            self._pool = httpcore2.AsyncConnectionPool(ssl_context=httpx2.create_ssl_context(trust_env=False),
                max_connections=2, max_keepalive_connections=1, network_backend=PinnedNetwork(), retries=0)

        async def handle_async_request(self, request):
            if request.url != expected or request.method not in {"POST", "GET", "DELETE"}:
                raise httpx2.TransportError("MCP route changed")
            if request.method != "DELETE":
                current()
            response = await super().handle_async_request(request)
            if (300 <= response.status_code < 400 or sum(len(k) + len(v) for k, v in response.headers.raw) > 32768
                    or response.headers.get("content-encoding", "identity").lower() != "identity"):
                await response.aclose()
                raise httpx2.TransportError("MCP reply policy rejected")
            response.stream = BoundedStream(response.stream)
            return response

    async with httpx2.AsyncClient(transport=ExactHTTP(), trust_env=False, follow_redirects=False,
            headers={"Accept-Encoding": "identity"}, timeout=httpx2.Timeout(4.0, read=25.0)) as client:
        async with streamable_http_client(str(expected), http_client=client, max_sse_event_size=MAX_MCP_WIRE_BYTES) as streams:
            yield streams


async def _list_tools(session) -> tuple[DiscoveredMCPTool, ...]:
    from mcp import types

    by_name = {}
    seen = set()
    cursor = None
    for _ in range(4):
        result = await session.list_tools(params=None if cursor is None else types.PaginatedRequestParams(cursor=cursor))
        if len(by_name) + len(result.tools) > MAX_MCP_TOOLS:
            raise MCPServiceError("plugin_mcp_tool_limit")
        for item in result.tools:
            if _NAME.fullmatch(item.name) is None or item.name in by_name:
                raise MCPServiceError("plugin_mcp_tool_invalid")
            by_name[item.name] = DiscoveredMCPTool(name=item.name, description=item.description or "",
                input_schema=item.input_schema, output_schema=item.output_schema)
        cursor = result.next_cursor
        if cursor is None:
            return tuple(by_name[name] for name in sorted(by_name))
        if len(cursor) > 1024 or cursor in seen:
            raise MCPServiceError("plugin_mcp_tool_invalid")
        seen.add(cursor)
    raise MCPServiceError("plugin_mcp_tool_limit")


@dataclass(frozen=True, slots=True)
class MCPResult:
    payload: dict
    is_error: bool


def _project_result(result) -> MCPResult:
    from mcp import types

    if not isinstance(result, types.CallToolResult) or len(result.content) > 32:
        raise MCPServiceError("plugin_mcp_result_invalid")
    if result.is_error:
        # Third-party error bodies may contain internal paths, headers or credentials.
        return MCPResult({"failure_code": "plugin_mcp_tool_failed"}, True)
    if result.structured_content is not None:
        if type(result.structured_content) is not dict:
            raise MCPServiceError("plugin_mcp_result_invalid")
        payload = result.structured_content
    else:
        # Rich content is not a grant to fetch references or import assets.
        payload = {"content": [{"type": "text", "text": item.text} if isinstance(item, types.TextContent)
                              else {"type": item.type, "omitted": True} for item in result.content]}
    _json_bound(payload, maximum=MAX_MCP_RESULT_BYTES)
    return MCPResult(payload, result.is_error)


def require_mcp_sdk() -> None:
    try:
        if (version("mcp"), version("mcp-types")) == ("2.3.0", "2.3.0"):
            return
    except PackageNotFoundError:
        pass
    raise MCPServiceError("plugin_mcp_sdk_unavailable")


def run_mcp(*, target: MCPProgram | MCPEndpoint, scratch: Path, timeout_seconds: float, current,
            tool: DiscoveredMCPTool | None = None, arguments: dict | None = None, before_call=None):
    """Probe explicitly, or issue exactly one SDK tools/call after rechecking its schema."""
    require_mcp_sdk()
    import anyio
    from mcp import Client

    if not 0 < timeout_seconds <= 30 or (tool is None) != (arguments is None) or (tool is None) != (before_call is None):
        raise ValueError("invalid MCP execution envelope")
    if tool is not None:
        if type(arguments) is not dict:
            raise MCPServiceError("plugin_mcp_arguments_invalid")
        _json_bound(arguments, maximum=MAX_MCP_ARGUMENT_BYTES)
        if not Draft202012Validator(tool.input_schema).is_valid(arguments):
            raise MCPServiceError("plugin_mcp_arguments_invalid")

    async def execute():
        failure = []
        output = None
        with anyio.fail_after(timeout_seconds):
            async with anyio.create_task_group() as tasks:
                async def watch():
                    while True:
                        await anyio.sleep(0.05)
                        try:
                            current()
                        except Exception as error:
                            failure.append(error)
                            tasks.cancel_scope.cancel()
                            return

                tasks.start_soon(watch)
                try:
                    current()
                    transport = _http(target, current) if isinstance(target, MCPEndpoint) else _stdio(target, scratch, current)
                    async with Client(transport, mode="legacy", read_timeout_seconds=timeout_seconds) as client:
                        listed = await _list_tools(client.session)
                        if tool is None:
                            output = listed
                        else:
                            if not any(item.name == tool.name and item.digest == tool.digest for item in listed):
                                raise MCPServiceError("plugin_mcp_tool_changed")
                            current()
                            before_call()
                            # Client.call_tool can drive input-request rounds or retry a header
                            # mismatch. This path never repeats tools/call or grants callbacks.
                            output = _project_result(await client.session.call_tool(tool.name, arguments,
                                allow_input_required=False, allow_claimed=False))
                finally:
                    tasks.cancel_scope.cancel()
        if failure:
            raise failure[0]
        return output

    return anyio.run(execute)
