"""Exact, owner-approved service registrations; installed packages are only proposals."""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Callable
from dataclasses import dataclass
import json
from pathlib import Path
from time import monotonic, time_ns
from typing import Annotated, Literal
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, ValidationError, field_validator, model_validator

from ..contracts import canonical_json_bytes, canonical_sha256
from ..conversations.history import _own_writer
from ..managed_runtime import ManagedRuntimeMaterializer
from ..store.store import _PinnedDirectoryAuthority, _atomic_write_bytes, _read_pinned_regular_file
from .catalog import Digest, ObjectId
from .manifest import Identifier, PluginPackage, _unique_object, package_path
from .mcp_host import ApprovedMCPHost, ApprovedMCPRoute, MCPAttemptStore
from .mcp_transport import DiscoveredMCPTool, MCPEndpoint, MCPProgram, MCPServiceError, capture_mcp_program, require_mcp_sdk, run_mcp


_SCHEMA = "yichen.llm_workbench.plugin-mcp.v1"
_MAX_ROUTES = 32
_MAX_TOOLS_PER_TURN = 32
_MAX_REGISTRY_BYTES = 4 * 1024 * 1024
_MAX_DECLARATION_BYTES = 16 * 1024
_REVIEW_SECONDS = 120
_PROBE_SECONDS = 12
_PUBLIC_OP_PREFIX = "conversation.framework.plugin.mcp."
_ToolName = Annotated[str, StringConstraints(pattern=r"^[A-Za-z0-9_.-]{1,96}$")]
_ProgramArg = Annotated[str, StringConstraints(max_length=512, pattern=r"^[^\x00-\x1f]*$")]


def _reject_nonfinite(_token):
    raise ValueError("nonfinite JSON")


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class MCPDeclaration(_Strict):
    schema_id: Literal["yichen.llm_workbench.plugin-mcp.v1"]
    transport: Literal["stdio", "streamable_http"]
    endpoint: str | None = Field(default=None, max_length=2048)
    arguments: tuple[_ProgramArg, ...] = Field(default=(), max_length=16)
    tools: tuple[_ToolName, ...] = Field(min_length=1, max_length=16)
    tool_approval: dict[_ToolName, Literal["conversation", "human"]] = Field(default_factory=dict, max_length=16)

    @model_validator(mode="after")
    def coherent(self):
        if (len(set(self.tools)) != len(self.tools) or not set(self.tool_approval) <= set(self.tools)
                or (self.transport == "stdio" and "conversation" in self.tool_approval.values())
                or sum(len(arg.encode("utf-8")) for arg in self.arguments) > 4096
                or (self.transport == "stdio") != (self.endpoint is None)
                or (self.endpoint is not None and self.arguments)):
            raise ValueError("MCP transport declaration is contradictory")
        if self.endpoint is not None:
            MCPEndpoint.parse(self.endpoint)
        return self

    @classmethod
    def from_package(cls, package: PluginPackage, path: str):
        try:
            if path not in package.manifest.mcp_configs or len(package.files[path]) > _MAX_DECLARATION_BYTES:
                raise ValueError
            raw = package.files[path]
            json.loads(raw, object_pairs_hook=_unique_object, parse_constant=_reject_nonfinite)
            return cls.model_validate_json(raw)
        except (MCPServiceError, KeyError, ValueError, RecursionError, UnicodeError) as error:
            raise MCPServiceError("plugin_mcp_declaration_invalid") from error


class MCPPluginRead(_Strict):
    plugin_id: Identifier
    expected_digest: Digest


class MCPProbe(MCPPluginRead):
    declaration: str = Field(min_length=1, max_length=240)
    request_id: ObjectId

    @field_validator("declaration")
    @classmethod
    def canonical_path(cls, value):
        return package_path(value)


class MCPCommit(_Strict):
    preview_id: ObjectId
    expected_sha256: Digest


class MCPRevoke(MCPPluginRead):
    route_id: ObjectId
    expected_sha256: Digest


MCP_OPERATIONS = {
    _PUBLIC_OP_PREFIX + "list": MCPPluginRead,
    _PUBLIC_OP_PREFIX + "probe": MCPProbe,
    _PUBLIC_OP_PREFIX + "commit": MCPCommit,
    _PUBLIC_OP_PREFIX + "revoke": MCPRevoke,
}


class MCPStoredRoute(_Strict):
    route_id: ObjectId
    plugin_id: Identifier
    package_digest: Digest
    declaration: str = Field(min_length=1, max_length=240)
    workspace_id: str = Field(min_length=1, max_length=256)
    subject_id: str = Field(min_length=1, max_length=256)
    endpoint: str | None = Field(default=None, max_length=2048)
    executable: str | None = Field(default=None, max_length=1024, repr=False)
    executable_sha256: Digest | None = None
    arguments: tuple[_ProgramArg, ...] = Field(default=(), max_length=16, repr=False)
    tools: tuple[DiscoveredMCPTool, ...] = Field(min_length=1, max_length=16)
    conversation_policy_tools: tuple[_ToolName, ...] = Field(default=(), max_length=16)
    approved_at_unix_ms: int = Field(ge=0)
    configuration_sha256: Digest

    @property
    def target(self):
        if self.endpoint is not None:
            return MCPEndpoint.parse(self.endpoint)
        return MCPProgram(self.executable, self.executable_sha256, self.arguments)

    @model_validator(mode="after")
    def coherent(self):
        package_path(self.declaration)
        names = tuple(item.name for item in self.tools)
        if ((self.endpoint is None) != (self.executable is not None and self.executable_sha256 is not None)
                or (self.endpoint is not None and (self.executable is not None or self.executable_sha256 is not None or self.arguments))
                or names != tuple(sorted(set(names)))
                or self.conversation_policy_tools != tuple(sorted(set(self.conversation_policy_tools)))
                or not set(self.conversation_policy_tools) <= set(names)
                or (self.endpoint is None and self.conversation_policy_tools)
                or canonical_sha256(self.model_dump(mode="json", exclude={"configuration_sha256"})) != self.configuration_sha256):
            raise ValueError("invalid MCP registration")
        _ = self.target
        return self

    @classmethod
    def make(cls, *, route_id, plugin_id, package_digest, declaration, workspace_id, subject_id, target, tools, conversation_policy_tools):
        values = {"route_id": route_id, "plugin_id": plugin_id, "package_digest": package_digest,
            "declaration": declaration, "workspace_id": workspace_id, "subject_id": subject_id,
            "endpoint": target.url if isinstance(target, MCPEndpoint) else None,
            "executable": target.executable if isinstance(target, MCPProgram) else None,
            "executable_sha256": target.sha256 if isinstance(target, MCPProgram) else None,
            "arguments": list(target.arguments) if isinstance(target, MCPProgram) else [],
            "tools": [item.model_dump(mode="json") for item in tools], "approved_at_unix_ms": time_ns() // 1_000_000,
            "conversation_policy_tools": list(conversation_policy_tools)}
        return cls.model_validate_json(canonical_json_bytes({**values, "configuration_sha256": canonical_sha256(values)}))

    def project(self) -> dict:
        return {"route_id": self.route_id, "declaration": self.declaration,
            "configuration_sha256": self.configuration_sha256,
            "transport": "streamable_http" if self.endpoint is not None else "stdio",
            "target": self.endpoint if self.endpoint is not None else self.executable,
            "executable_sha256": self.executable_sha256, "arguments": list(self.arguments),
            "tools": [item.model_dump(mode="json") for item in self.tools],
            "conversation_policy_tools": list(self.conversation_policy_tools),
            "checked_at_unix_ms": self.approved_at_unix_ms}


class _Registry(_Strict):
    version: Literal[1] = 1
    routes: dict[ObjectId, MCPStoredRoute] = Field(default_factory=dict, max_length=_MAX_ROUTES)

    @model_validator(mode="after")
    def routes_are_unique(self):
        routes = tuple(self.routes.values())
        if (any(key != row.route_id for key, row in self.routes.items())
                or len({(row.workspace_id, row.plugin_id, row.package_digest, row.declaration) for row in routes}) != len(routes)):
            raise ValueError("MCP registration is ambiguous")
        return self


@dataclass(slots=True)
class _Preview:
    actor: object
    request: MCPProbe
    expires: float
    preview_id: str
    route: MCPStoredRoute | None = None
    cancelled: bool = False
    committed: bool = False


class PluginMCPRegistry:
    """Native owner only. No discovery/start on catalog read, restore, or plugin install."""

    def __init__(self, owner, root: Path, *, select_program, confirm, load_package, current_package, read_only=False):
        self._owner, self._select_program, self._confirm = owner, select_program, confirm
        self._load_package, self._current_package = load_package, current_package
        self._root = root
        self._scratch = root / "scratch"
        self._index = root / "registrations.json"
        self._read_only = read_only
        self._unknown = self._closed = self._busy = False
        self._previews: OrderedDict[str, _Preview] = OrderedDict()
        self._hosts: dict[str, ApprovedMCPHost] = {}
        self._bundles: OrderedDict[tuple[str, ...], object] = OrderedDict()
        if read_only:
            self._writer = self._attempts = None
            self._registry = self._read_historical_registry()
            return
        with _PinnedDirectoryAuthority((root, self._scratch), create=True):
            self._writer = _own_writer(root / "registrations.lock")
            try:
                try:
                    self._registry = _Registry.model_validate_json(_read_pinned_regular_file(self._index, max_bytes=_MAX_REGISTRY_BYTES))
                except FileNotFoundError:
                    self._registry = _Registry()
                self._attempts = MCPAttemptStore(root / "attempts")
            except BaseException:
                self._writer.close()
                raise

    def _read_historical_registry(self):
        try:
            return _Registry.model_validate_json(_read_pinned_regular_file(self._index, max_bytes=_MAX_REGISTRY_BYTES))
        except FileNotFoundError:
            return _Registry()

    def close(self):
        with self._owner._guard:
            if not self._closed:
                self._closed = True
                self._previews.clear()
                self._hosts.clear()
                self._bundles.clear()
                if self._writer is not None:
                    self._writer.close()

    def _state(self):
        self._owner._open()
        if self._closed or self._unknown:
            raise MCPServiceError("plugin_mcp_registry_unavailable")
        if self._writer is not None:
            self._writer.verify_live_epoch_hold()
        return self._registry

    def _write(self, routes):
        if self._read_only:
            raise MCPServiceError("plugin_dependency_mcp_owner_unavailable")
        current = self._state()
        if len(routes) > _MAX_ROUTES:
            raise MCPServiceError("plugin_mcp_registry_capacity")
        candidate = _Registry(routes=routes)
        raw = canonical_json_bytes(candidate.model_dump(mode="json"))
        if len(raw) > _MAX_REGISTRY_BYTES:
            raise MCPServiceError("plugin_mcp_registry_capacity")
        try:
            _atomic_write_bytes(self._index, raw, stage="workbench.plugin.mcp.register")
        except (OSError, RuntimeError, ValueError):
            self._unknown = True
            raise MCPServiceError("plugin_mcp_result_unknown") from None
        self._registry = candidate
        self._bundles.clear()
        self._hosts = {key: host for key, host in self._hosts.items() if key in routes and routes[key] == current.routes.get(key)}

    @staticmethod
    def _belongs(route, actor, plugin_id, package_digest):
        return (route.workspace_id, route.subject_id, route.plugin_id, route.package_digest) == (
            actor.workspace_id, actor.subject_id, plugin_id, package_digest)

    def _retire_previews(self):
        for key, preview in tuple(self._previews.items()):
            if preview.expires <= monotonic():
                self._previews.pop(key)

    @staticmethod
    def _preview_response(preview):
        return {"request_id": preview.request.request_id, "preview_id": preview.preview_id,
            "status": "cancelled" if preview.cancelled else "approved" if preview.committed else "review",
            "route": None if preview.route is None else preview.route.project()}

    def dispatch(self, operation, payload, *, cancelled: Callable[[], bool] | None = None):
        try:
            request = MCP_OPERATIONS[operation].model_validate(payload)
        except (KeyError, ValidationError) as error:
            raise MCPServiceError("request_invalid") from error
        actor = self._owner._actor()
        if not actor.core_admin:
            raise MCPServiceError("plugin_mcp_access_denied")
        if self._read_only and isinstance(request, (MCPProbe, MCPCommit, MCPRevoke)):
            raise MCPServiceError("plugin_dependency_mcp_owner_unavailable")
        if isinstance(request, MCPProbe):
            return self._probe(actor, request, cancelled=cancelled)
        if isinstance(request, MCPCommit):
            return self._commit(actor, request, cancelled=cancelled)
        with self._owner._guard:
            package = self._load_package(actor, request.plugin_id, request.expected_digest)
            state = self._state()
            own = {key: row for key, row in state.routes.items() if self._belongs(row, actor, request.plugin_id, request.expected_digest)}
            if isinstance(request, MCPRevoke):
                route = own.get(request.route_id)
                if route is None:
                    return {"route_id": request.route_id, "revoked": False}
                if route.configuration_sha256 != request.expected_sha256:
                    raise MCPServiceError("plugin_mcp_revision_conflict")
                self._write({key: row for key, row in state.routes.items() if key != request.route_id})
                return {"route_id": request.route_id, "revoked": True}
            return {"plugin_id": request.plugin_id, "package_digest": request.expected_digest,
                    "declarations": [{"path": path, "transport": self._transport(package, path)} for path in package.manifest.mcp_configs],
                    "routes": [row.project() for row in own.values()]}

    @staticmethod
    def _transport(package, path):
        try:
            return MCPDeclaration.from_package(package, path).transport
        except MCPServiceError:
            return "invalid"

    def _probe(self, actor, request: MCPProbe, *, cancelled):
        key = canonical_sha256([actor.workspace_id, actor.subject_id, request.request_id])
        with self._owner._guard:
            self._state()
            self._retire_previews()
            previous = self._previews.get(key)
            if previous is not None:
                if previous.actor != actor or previous.request != request:
                    raise MCPServiceError("plugin_mcp_request_conflict")
                if previous.route is None and not previous.cancelled:
                    raise MCPServiceError("plugin_mcp_review_busy")
                return self._preview_response(previous)
            if self._busy:
                raise MCPServiceError("plugin_mcp_review_busy")
            package = self._load_package(actor, request.plugin_id, request.expected_digest)
            declaration = MCPDeclaration.from_package(package, request.declaration)
            if any(self._belongs(row, actor, request.plugin_id, request.expected_digest) and row.declaration == request.declaration
                   for row in self._registry.routes.values()):
                raise MCPServiceError("plugin_mcp_already_approved")
            self._busy = True
            preview = _Preview(actor, request, monotonic() + _REVIEW_SECONDS, uuid4().hex)
            self._previews[key] = preview
            while len(self._previews) > 4:
                self._previews.popitem(last=False)

        def current():
            with self._owner._guard:
                self._state()
                if ((cancelled is not None and cancelled()) or self._owner._actor() != actor or self._previews.get(key) is not preview
                        or monotonic() >= preview.expires
                        or not self._current_package(actor.workspace_id, actor.subject_id, request.plugin_id,
                                                     request.expected_digest, False)):
                    raise MCPServiceError("plugin_mcp_review_expired")

        try:
            require_mcp_sdk()
            if declaration.transport == "stdio":
                selected = self._select_program()
                if selected is None:
                    preview.cancelled = True
                    return self._preview_response(preview)
                target = capture_mcp_program(selected, declaration.arguments)
                details = {"transport": "stdio", "target": target.executable, "program_sha256": target.sha256,
                           "arguments": list(target.arguments)}
            else:
                target = MCPEndpoint.parse(declaration.endpoint)
                details = {"transport": "streamable_http", "target": target.url, "program_sha256": None, "arguments": []}
            current()
            if self._confirm("probe", {**details, "plugin": request.plugin_id,
                    "package_digest": request.expected_digest, "tools": [{"name": name, "sha256": None,
                        "approval": declaration.tool_approval.get(name, "human")} for name in declaration.tools]}) is not True:
                preview.cancelled = True
                return self._preview_response(preview)
            current()
            found = run_mcp(target=target, scratch=self._scratch, timeout_seconds=_PROBE_SECONDS, current=current)
            tools = tuple(item for item in found if item.name in declaration.tools)
            if {item.name for item in tools} != set(declaration.tools):
                raise MCPServiceError("plugin_mcp_tool_not_exported")
            with self._owner._guard:
                current()
                preview.route = MCPStoredRoute.make(route_id=preview.preview_id,
                    plugin_id=request.plugin_id, package_digest=request.expected_digest,
                    declaration=request.declaration, workspace_id=actor.workspace_id, subject_id=actor.subject_id,
                    target=target, tools=tools, conversation_policy_tools=tuple(sorted(name for name, mode in declaration.tool_approval.items()
                                                                                    if mode == "conversation")))
                preview.expires = monotonic() + _REVIEW_SECONDS
                return self._preview_response(preview)
        except MCPServiceError:
            raise
        except Exception:
            raise MCPServiceError("plugin_mcp_probe_failed") from None
        finally:
            with self._owner._guard:
                self._busy = False
                if preview.route is None and not preview.cancelled:
                    self._previews.pop(key, None)

    def _commit(self, actor, request: MCPCommit, *, cancelled):
        with self._owner._guard:
            state = self._state()
            saved = state.routes.get(request.preview_id)
            if saved is not None:
                if (saved.workspace_id, saved.subject_id, saved.configuration_sha256) != (
                        actor.workspace_id, actor.subject_id, request.expected_sha256):
                    raise MCPServiceError("plugin_mcp_review_expired")
                return {"route_id": saved.route_id, "configuration_sha256": saved.configuration_sha256, "status": "approved"}
            self._retire_previews()
            preview = next((item for item in self._previews.values() if item.preview_id == request.preview_id and item.actor == actor), None)
            if preview is None or preview.route is None or preview.route.configuration_sha256 != request.expected_sha256:
                raise MCPServiceError("plugin_mcp_review_expired")
            route = preview.route
            if self._busy:
                raise MCPServiceError("plugin_mcp_review_busy")
            if preview.committed and route.route_id in state.routes:
                return {"route_id": route.route_id, "configuration_sha256": route.configuration_sha256, "status": "approved"}
            if preview.committed:
                raise MCPServiceError("plugin_mcp_review_expired")
            self._load_package(actor, route.plugin_id, route.package_digest)
            self._busy = True
        try:
            require_mcp_sdk()
            if self._confirm("commit", {"transport": "streamable_http" if route.endpoint else "stdio",
                    "target": route.endpoint or route.executable, "program_sha256": route.executable_sha256,
                    "arguments": list(route.arguments), "plugin": route.plugin_id, "package_digest": route.package_digest,
                    "tools": [{"name": tool.name, "sha256": tool.digest, "approval": (
                        "conversation" if tool.name in route.conversation_policy_tools else "human")} for tool in route.tools]}) is not True:
                return {"route_id": route.route_id, "configuration_sha256": route.configuration_sha256, "status": "cancelled"}
            with self._owner._guard:
                state = self._state()
                if ((cancelled is not None and cancelled()) or self._owner._actor() != actor or preview.expires <= monotonic()
                        or not any(item is preview for item in self._previews.values())):
                    raise MCPServiceError("plugin_mcp_review_expired")
                self._load_package(actor, route.plugin_id, route.package_digest)
                if any(self._belongs(row, actor, route.plugin_id, route.package_digest) and row.declaration == route.declaration
                       for row in state.routes.values()):
                    raise MCPServiceError("plugin_mcp_already_approved")
                self._write({**state.routes, route.route_id: route})
                preview.committed = True
                return {"route_id": route.route_id, "configuration_sha256": route.configuration_sha256, "status": "approved"}
        finally:
            with self._owner._guard:
                self._busy = False

    def forget_plugin(self, actor, plugin_id, digest):
        state = self._state()
        kept = {key: row for key, row in state.routes.items() if not self._belongs(row, actor, plugin_id, digest)}
        if kept != state.routes:
            self._write(kept)

    def has_registration(self, actor, plugin_id, digest):
        if self._read_only:
            return False
        matching = any(self._belongs(row, actor, plugin_id, digest) for row in self._state().routes.values())
        if matching:
            require_mcp_sdk()
        return matching

    def _live(self, route):
        if self._read_only:
            return False
        with self._owner._guard:
            try:
                return (self._state().routes.get(route.route_id) == route and self._current_package(
                    route.workspace_id, route.subject_id, route.plugin_id, route.package_digest, True))
            except (OSError, RuntimeError, ValueError):
                return False

    def _host(self, route):
        host = self._hosts.get(route.route_id)
        if host is None:
            host = self._hosts[route.route_id] = ApprovedMCPHost(route=ApprovedMCPRoute(route.route_id,
                route.configuration_sha256, route.target, route.tools, route.approved_at_unix_ms),
                attempts=self._attempts, scratch=self._scratch, live=lambda: self._live(route))
        return host

    def scoped_routes(self, actor, packages):
        if self._read_only:
            return ()
        selected = {(item.manifest.plugin_id, item.digest) for item in packages}
        return tuple(sorted((row for row in self._state().routes.values()
            if (row.plugin_id, row.package_digest) in selected and row.workspace_id == actor.workspace_id), key=lambda row: row.route_id))

    def bundle(self, routes, allowed_refs=None):
        if self._read_only or not routes:
            return None
        require_mcp_sdk()
        key = tuple(row.configuration_sha256 for row in routes) + (() if allowed_refs is None else (canonical_sha256(sorted(allowed_refs)),))
        known = self._bundles.get(key)
        if known is not None:
            self._bundles.move_to_end(key)
            return known
        hosts = tuple(self._host(row) for row in routes)
        count = sum(1 for host in hosts for descriptor in host.descriptors
                    if allowed_refs is None or descriptor.descriptor_ref in allowed_refs)
        if count == 0:
            return None
        if count > _MAX_TOOLS_PER_TURN:
            raise MCPServiceError("plugin_mcp_tool_limit")
        bundle = ManagedRuntimeMaterializer(mcp_registrations=tuple(host.registration for host in hosts)).materialize_interactive_mcp(
            declarations=tuple(host.entry for host in hosts), allowed_descriptor_refs=allowed_refs)
        self._bundles[key] = bundle
        while len(self._bundles) > 16:
            self._bundles.popitem(last=False)
        return bundle

    def tool(self, routes, ref):
        for row in routes:
            host = self._host(row)
            if tool := host.tool(ref):
                return row, tool
        return None
