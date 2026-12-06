"""An exact MCP route and its durable, single-dispatch Attempt receipts."""

from __future__ import annotations

from collections.abc import Callable, Mapping
from contextvars import ContextVar
from dataclasses import dataclass, field
from pathlib import Path
from threading import BoundedSemaphore, RLock
from time import monotonic_ns, time_ns

from ..artifacts import ArtifactEncoding
from ..budget import BudgetLimitVector, ToolAttemptReservationProfile
from ..contracts import ErrorEnvelope, ToolAttemptState, ToolExecutionDisposition, _thaw_json_containers, canonical_json_bytes, canonical_sha256
from ..generated_digests import create_with_digests
from ..managed_runtime import (
    ManagedMCPRuntimeBinding, ManagedMCPRuntimeProfileBinding, ManagedMCPRuntimeRegistration,
    ManagedRuntimeVerificationState,
)
from ..management_catalog import ManagedMCPEntry, ManagedMCPToolDeclaration
from ..measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from ..store.store import _PinnedDirectoryAuthority, _atomic_write_bytes, _read_pinned_regular_file
from ..tools.mcp_adapter import ManagedMCPDescriptorAdapter, ManagedMCPToolSpec
from ..tools.result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes
from ..tools.tool_attempt_records import ToolBackendOutcome
from .mcp_transport import MAX_MCP_RESULT_BYTES, DiscoveredMCPTool, MCPEndpoint, MCPProgram, MCPServiceError, run_mcp


_AUTHORITY = "workbench.conversation.plugin-mcp.v1"
_PERMISSION = "conversation.plugin.mcp.execute"
_ATTEMPT_BYTES = 2 * MAX_MCP_RESULT_BYTES + 8192
_MAX_ATTEMPTS = 4096
_TIMEOUT_MS = 20_000
_MCP_PREFIX = "mcp-tool:"


def is_plugin_mcp_ref(ref):
    return type(ref) is str and ref.startswith(_MCP_PREFIX)


@dataclass(frozen=True, slots=True)
class ApprovedMCPRoute:
    route_id: str
    configuration_sha256: str
    target: MCPProgram | MCPEndpoint = field(repr=False)
    tools: tuple[DiscoveredMCPTool, ...]
    approved_at_unix_ms: int


@dataclass(slots=True)
class MCPDispatch:
    execution_id: str
    descriptor_ref: str
    arguments_sha256: str
    current: Callable[[], bool] = field(repr=False)
    started: bool = False


_dispatch: ContextVar[MCPDispatch | None] = ContextVar("conversation_plugin_mcp_dispatch", default=None)


def run_plugin_mcp_effect(effect, turn, call, *, record, authorize_dispatch):
    """Keep the existing scheduler and single-use approval, then issue an exact wire fence."""
    bundle = turn.spec.plugin_mcp_bundle
    mark = _dispatch.set(None)
    issued = False

    def authorize():
        nonlocal issued
        recheck = turn.binding.check_plugin_mcp
        if (issued or bundle is None or call.descriptor_ref not in bundle.backends or recheck is None
                or authorize_dispatch() is not True):
            return False
        issued = True
        _dispatch.set(MCPDispatch(turn.execution_id, call.descriptor_ref, canonical_sha256(call.arguments),
            lambda: recheck(call.descriptor_ref, call.arguments) is True))
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _dispatch.reset(mark)


class MCPAttemptStore:
    """Small exact receipts; a surviving intent is unresolved, never permission to resend."""

    def __init__(self, root: Path):
        self.root = root
        self._lock = RLock()
        with _PinnedDirectoryAuthority((root,), create=True):
            self._count = sum(1 for name in root.iterdir() if name.suffix == ".json")

    def _path(self, scope: tuple[str, ...], idempotency_key: str) -> Path:
        return self.root / (canonical_sha256([*scope, idempotency_key]) + ".json")

    def lookup(self, scope, idempotency_key, attempt_ref, request_sha256):
        import json

        with self._lock:
            path = self._path(scope, idempotency_key)
            try:
                row = json.loads(_read_pinned_regular_file(path, max_bytes=_ATTEMPT_BYTES))
            except FileNotFoundError:
                return None
            if (type(row) is not dict or set(row) != {"version", "attempt_ref", "request_sha256", "outcome"}
                    or row["version"] != 1 or row["attempt_ref"] != attempt_ref or row["request_sha256"] != request_sha256):
                raise MCPServiceError("plugin_mcp_attempt_conflict")
            result = row["outcome"]
            if result is None:
                return False
            result = ToolBackendOutcome.model_validate(result)
            if result.attempt_ref != attempt_ref or any(item.authority_ref != _AUTHORITY for item in result.measurement_provenance):
                raise MCPServiceError("plugin_mcp_attempt_conflict")
            return result

    def begin(self, scope, idempotency_key, attempt_ref, request_sha256):
        with self._lock:
            if self.lookup(scope, idempotency_key, attempt_ref, request_sha256) is not None:
                raise MCPServiceError("plugin_mcp_attempt_already_started")
            if self._count >= _MAX_ATTEMPTS:
                raise MCPServiceError("plugin_mcp_attempt_capacity")
            self._count += 1
            self._write(scope, idempotency_key, attempt_ref, request_sha256, None)

    def finish(self, scope, idempotency_key, attempt_ref, request_sha256, outcome):
        with self._lock:
            if self.lookup(scope, idempotency_key, attempt_ref, request_sha256) is not False:
                raise MCPServiceError("plugin_mcp_attempt_conflict")
            self._write(scope, idempotency_key, attempt_ref, request_sha256, outcome.model_dump(mode="json"))

    def _write(self, scope, idempotency_key, attempt_ref, request_sha256, outcome):
        payload = canonical_json_bytes({"version": 1, "attempt_ref": attempt_ref,
                                       "request_sha256": request_sha256, "outcome": outcome})
        if len(payload) > _ATTEMPT_BYTES:
            raise MCPServiceError("plugin_mcp_attempt_capacity")
        _atomic_write_bytes(self._path(scope, idempotency_key), payload, stage="workbench.plugin.mcp.attempt")


class ApprovedMCPHost:
    def __init__(self, *, route: ApprovedMCPRoute, attempts: MCPAttemptStore, scratch: Path, live: Callable[[], bool]):
        self.route, self._attempts, self._scratch, self._live = route, attempts, scratch, live
        self._slot = BoundedSemaphore(1)
        route_ref = "plugin-mcp:" + route.route_id
        self.entry = ManagedMCPEntry(entry_ref=route_ref, desired_enabled=True, server_ref=route_ref,
            managed_connection_ref=route_ref + ":connection", configuration_ref=route_ref + ":configuration",
            configuration_sha256=route.configuration_sha256, tools=tuple(
                ManagedMCPToolDeclaration(managed_tool_ref=tool.name, display_name=tool.name,
                    description=tool.description or "Invoke the approved MCP tool.", input_schema=tool.input_schema,
                    output_schema=tool.output_schema or {"type": "object"}, timeout_ms=_TIMEOUT_MS)
                for tool in route.tools))
        self._tools = {item.name: item for item in route.tools}
        security = dict(execution_authority_ref=_AUTHORITY, permission_authority_ref=_AUTHORITY,
            permission_refs=(_PERMISSION,), authorization_policy_ref="conversation.framework.approval.v1",
            sandbox_policy_ref=("workbench.plugin-mcp.user-program-job.v1" if isinstance(route.target, MCPProgram)
                else "workbench.plugin-mcp.no-local-process.v1"),
            network_policy_ref=("workbench.plugin-mcp.user-program-os-access.v1" if isinstance(route.target, MCPProgram)
                else "workbench.plugin-mcp.exact-origin.v1"), managed_asset_refs=())
        self._descriptors = {tool.managed_tool_ref: ManagedMCPDescriptorAdapter().adapt(ManagedMCPToolSpec.create(
            server_ref=route_ref, server_configuration_sha256=route.configuration_sha256,
            managed_tool_ref=tool.managed_tool_ref, display_name=tool.display_name, description=tool.description,
            input_schema=tool.input_schema, output_schema=tool.output_schema, **security,
            credential_authority_ref=None, required_capability_refs=(), timeout_ms=tool.timeout_ms,
            healthy=True, checked_at_unix_ms=route.approved_at_unix_ms)) for tool in self.entry.tools}
        reserved = tool_result_reservation_bytes(canonical_max_bytes=MAX_MCP_RESULT_BYTES,
                                                 policy=default_tool_output_projection_policy())
        profiles = {name: ToolAttemptReservationProfile.create(
            profile_ref="plugin-mcp-profile:" + canonical_sha256(descriptor.descriptor_ref),
            descriptor_ref=descriptor.descriptor_ref, descriptor_sha256=descriptor.descriptor_sha256,
            cost_class_ref=descriptor.cost_class_ref, rate_scope_ref=descriptor.rate_scope_ref,
            retry_policy_ref=descriptor.retry_policy_ref, timeout_ms=_TIMEOUT_MS,
            reservation=BudgetLimitVector.from_overrides(wall_time_ms=_TIMEOUT_MS, active_time_ms=_TIMEOUT_MS,
                tool_cost_units=1, **reserved)) for name, descriptor in self._descriptors.items()}
        self._binding = ManagedMCPRuntimeBinding.create(server_ref=route_ref,
            managed_connection_ref=self.entry.managed_connection_ref, configuration_ref=self.entry.configuration_ref,
            **security, profile_bindings=tuple(ManagedMCPRuntimeProfileBinding(managed_tool_ref=name,
                profile_ref=profile.profile_ref, profile_sha256=profile.profile_sha256) for name, profile in profiles.items()),
            v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True, measured_usage=True,
            measurement_provenance=True, caller_identity_binding=True, checked_at_unix_ms=route.approved_at_unix_ms,
            configuration_sha256=route.configuration_sha256)
        self.registration = ManagedMCPRuntimeRegistration(self.entry.entry_ref, tuple(profiles.values()), self,
            ManagedRuntimeVerificationState.VERIFIED)

    @property
    def descriptors(self):
        return tuple(self._descriptors.values())

    def tool(self, descriptor_ref: str):
        return next((self._tools[name] for name, descriptor in self._descriptors.items()
                     if descriptor.descriptor_ref == descriptor_ref), None)

    def describe_managed_mcp_runtime(self, *, server_ref, managed_connection_ref, configuration_ref):
        if (server_ref, managed_connection_ref, configuration_ref) != (self.entry.server_ref,
                self.entry.managed_connection_ref, self.entry.configuration_ref) or not self._live():
            raise MCPServiceError("plugin_mcp_service_unavailable")
        return self._binding

    def _scope(self, server_ref, configuration_sha256, managed_tool_ref):
        if (server_ref != self.entry.server_ref or configuration_sha256 != self.entry.configuration_sha256
                or managed_tool_ref not in self._tools):
            raise MCPServiceError("plugin_mcp_service_unavailable")
        return server_ref, configuration_sha256, managed_tool_ref

    def query_managed_tool(self, *, server_ref, configuration_sha256, managed_tool_ref, attempt_ref, idempotency_key, control):
        control.assert_current_authority()
        scope = self._scope(server_ref, configuration_sha256, managed_tool_ref)
        if control.attempt_ref != attempt_ref:
            raise MCPServiceError("plugin_mcp_attempt_conflict")
        result = self._attempts.lookup(scope, idempotency_key, attempt_ref, control.request_sha256)
        return None if result is False else result

    reconcile_managed_tool = query_managed_tool

    def execute_managed_tool(self, *, server_ref, configuration_sha256, managed_tool_ref, request, control):
        control.assert_request(request)
        control.assert_current_authority(allow_observation=False)
        descriptor = self._descriptors.get(managed_tool_ref)
        dispatch = _dispatch.get()
        arguments = _thaw_json_containers(request.arguments)
        if (dispatch is None or dispatch.started or descriptor is None or not isinstance(request.arguments, Mapping)
                or (request.execution_id, request.descriptor_ref, canonical_sha256(arguments)) != (
                    dispatch.execution_id, dispatch.descriptor_ref, dispatch.arguments_sha256)
                or request.descriptor_ref != descriptor.descriptor_ref or request.descriptor_sha256 != descriptor.descriptor_sha256
                or request.source_artifacts):
            raise MCPServiceError("plugin_mcp_dispatch_denied")
        dispatch.started = True
        scope = self._scope(server_ref, configuration_sha256, managed_tool_ref)
        existing = self._attempts.lookup(scope, request.idempotency_key, request.attempt_ref, request.request_sha256)
        if existing is False:
            return self._outcome(request, state="unknown", code="plugin_mcp_result_unknown")
        if existing is not None:
            return existing
        started = monotonic_ns()
        sent = False

        def current():
            control.assert_current_authority(allow_observation=False)
            control.checkpoint_deadline()
            control.raise_if_cancelled()
            if not self._live() or dispatch.current() is not True:
                raise MCPServiceError("plugin_mcp_grant_revoked")

        def begin():
            nonlocal sent
            current()
            self._attempts.begin(scope, request.idempotency_key, request.attempt_ref, request.request_sha256)
            sent = True
            current()

        try:
            current()
            if not self._slot.acquire(blocking=False):
                return self._outcome(request, state="failed", code="plugin_mcp_busy")
            try:
                result = run_mcp(target=self.route.target, scratch=self._scratch, current=current,
                    timeout_seconds=min(_TIMEOUT_MS, control.remaining_timeout_ms()) / 1000,
                    tool=self._tools[managed_tool_ref], arguments=arguments, before_call=begin)
            finally:
                self._slot.release()
            outcome = self._outcome(request, state="failed" if result.is_error else "succeeded", elapsed_ns=monotonic_ns() - started,
                executed=True, payload=result.payload, code="plugin_mcp_tool_failed" if result.is_error else None)
        except Exception:
            outcome = self._outcome(request, state="unknown" if sent else "failed", elapsed_ns=monotonic_ns() - started,
                code="plugin_mcp_result_unknown" if sent else "plugin_mcp_not_dispatched")
        if sent:
            try:
                self._attempts.finish(scope, request.idempotency_key, request.attempt_ref, request.request_sha256, outcome)
            except (OSError, RuntimeError, ValueError):
                return self._outcome(request, state="unknown", code="plugin_mcp_result_unknown")
        return outcome

    @staticmethod
    def _outcome(request, *, state, code=None, executed=False, payload=None, elapsed_ns=0):
        unknown = state == "unknown"
        if payload is None:
            payload = {"failure_code": code}
        now = time_ns() // 1_000_000
        fingerprint = canonical_sha256([request.request_sha256, state, payload])
        receipt = "plugin-mcp-receipt:" + fingerprint
        elapsed = max(0, elapsed_ns // 1_000_000)
        provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
            authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.MCP_RECEIPT, source_receipt_ref=receipt,
            source_receipt_sha256=fingerprint, attempt_ref=request.attempt_ref, generation=request.generation,
            method_ref="workbench.plugin-mcp.sdk-wire-and-attempt.v1", measured_at_unix_ms=now, cumulative=True)
        return ToolBackendOutcome.create(attempt_ref=request.attempt_ref, result_ref="plugin-mcp-result:" + fingerprint,
            state=ToolAttemptState.OUTCOME_UNKNOWN if unknown else ToolAttemptState(state),
            disposition=(ToolExecutionDisposition.OUTCOME_UNKNOWN if unknown else
                ToolExecutionDisposition.EXECUTED_WITH_EFFECT if executed else ToolExecutionDisposition.NOT_EXECUTED),
            executed=None if unknown else executed, effect=None if unknown else executed,
            effect_ref="plugin-mcp-effect:" + fingerprint if executed else None, outcome_known=not unknown,
            retryable=False, receipt_ref=receipt, responsibility_receipt_ref=receipt if unknown else None,
            measurement_responsibility_receipt_ref=receipt if unknown else None, payload=payload,
            media_type="application/json", encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=(MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.from_framework_usage(
                wall_time_ms=elapsed, active_time_ms=elapsed, tool_cost_units=int(executed))),
            measurement_provenance=(provenance,), error=None if code is None else ErrorEnvelope(code=code,
                message="MCP tool execution did not complete successfully", retryable=False), completed_at_unix_ms=now)
