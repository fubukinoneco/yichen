"""Workbench borrows a bounded, exact MCP call from the Sequence owner."""
from __future__ import annotations

from collections import OrderedDict
from dataclasses import dataclass
import re
from threading import Lock
from time import sleep, time_ns
from weakref import ReferenceType, ref

from jsonschema import Draft202012Validator

from core.conversation_framework.contracts import ToolCapability
from core.conversation_framework.sequence_effect_lease import (
    MCP_DESCRIPTOR_REF, _authorized_offer_for_backend, _capture, _checkpoint_policy_offer,
    _release_mcp_lease_for_supervisor,
)
from core.conversation_framework.tools import _tool_bundle
from core.shared.sequence_mcp_wire import MCP_BORROW_OPERATION, MCP_BORROW_ROUTE

from .artifacts import ArtifactEncoding
from .contracts import ErrorEnvelope, ToolAttemptState, ToolExecutionDisposition, _thaw_json_containers, canonical_json_bytes, canonical_sha256
from .generated_digests import create_with_digests
from .measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .task_runtime_tools import current_tool_failure
from .tools.descriptors import ToolEffectClass
from .tools.tool_attempt_records import ToolBackendOutcome


_PACKAGE = re.compile(r"user\.tools\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*")
_DIGEST = re.compile(r"[a-f0-9]{64}")
_MAX_BYTES = 64 * 1024
_NOT_EXECUTED = "llm.workbench.sequence.mcp_not_executed"
_UNKNOWN = "llm.workbench.sequence.mcp_outcome_unknown"
_AUTHORITY = "host:beichen.sequence.shared-mcp.v1"
_FIELDS = {"package_id", "version", "resource_sha256", "label", "tool_name", "input_schema", "timeout_seconds"}
_MAX_DISCLOSURES = 32


@dataclass(frozen=True, slots=True)
class _McpDisclosure:
    binding: ReferenceType
    scope_sha256: str
    rows: dict[str, dict]


class SharedMcpTransport:
    descriptor_ref = MCP_DESCRIPTOR_REF

    def __init__(self, gateway, *, scope, turn_scope, preference):
        self._gateway, self._scope, self._turn_scope, self._preference = gateway, scope, turn_scope, preference
        self._lock = Lock()
        self._offers: dict[str, _McpDisclosure] = {}
        self._awaiting = OrderedDict()

    def _request(self, kind, payload, *, timeout=3.5):
        return self._gateway.request(parent_request_id=MCP_BORROW_ROUTE, operation=MCP_BORROW_OPERATION,
                                     payload={"kind": kind, **payload}, timeout_seconds=timeout)

    @staticmethod
    def arguments_valid(arguments):
        return (type(arguments) is dict and set(arguments) == {"package_id", "arguments"}
                and type(arguments["package_id"]) is str and len(arguments["package_id"]) <= 128
                and _PACKAGE.fullmatch(arguments["package_id"]) is not None
                and type(arguments["arguments"]) is dict and len(canonical_json_bytes(arguments)) <= _MAX_BYTES)

    def offer(self, scope, package_id):
        result = self._request("offer", {"scope": scope, "package_id": package_id})
        return self._validate_offer(package_id, result.get("offer")) if result.get("state") == "available" else None

    @staticmethod
    def _validate_offer(package_id, entry):
        if (type(entry) is not dict or set(entry) != _FIELDS
                or entry["package_id"] != package_id or type(entry["resource_sha256"]) is not str
                or _DIGEST.fullmatch(entry["resource_sha256"]) is None or type(entry["input_schema"]) is not dict
                or type(entry["tool_name"]) is not str or len(entry["tool_name"]) > 128
                or type(entry["version"]) is not str or len(entry["version"]) > 128):
            return None
        return entry

    def discover(self, binding, turn_id):
        saved = None
        try:
            if self._preference()["enabled"] is not True:
                return []
            scope = self._turn_scope(binding, turn_id)
            result = self._request("offer", {"scope": scope, "package_id": None})
            offers = result.get("offers")
            if result.get("state") != "available" or type(offers) is not list or len(offers) > 32:
                return []
            rows = {}
            for item in offers:
                package_id = item.get("package_id") if type(item) is dict else None
                if type(package_id) is not str or _PACKAGE.fullmatch(package_id) is None:
                    return []
                entry = self._validate_offer(package_id, item)
                if entry is None or package_id in rows:
                    return []
                rows[package_id] = entry
            if not rows or self._preference()["enabled"] is not True or self._turn_scope(binding, turn_id) != scope:
                return []
            alerts = result.get("monitoring_alerts")
            if type(alerts) is not str or len(alerts) > 1800:
                alerts = ''
            scope_sha256 = canonical_sha256(scope)
            with self._lock:
                for key, offer in tuple(self._offers.items()):
                    if offer.binding() is None:
                        del self._offers[key]
                if turn_id in self._offers or len(self._offers) >= _MAX_DISCLOSURES:
                    return []  # Never evict the pins already disclosed to another live turn.
                saved = self._offers[turn_id] = _McpDisclosure(ref(binding), scope_sha256, rows)
            # A turn can retire while discovery is in flight; never keep a late registration.
            if (self._turn_scope(binding, turn_id) == scope
                    and self._get_disclosure(binding, turn_id, scope) is saved):
                # Untrusted schema data appears as catalog content, never a policy instruction.
                return ([{"package_id": entry["package_id"], "tool_name": entry["tool_name"],
                          "input_schema": entry["input_schema"]} for entry in rows.values()], alerts)
        except Exception:
            pass
        if saved is not None:
            self.release_disclosure(turn_id, expected=saved)
        return []

    def release_disclosure(self, turn_id, *, expected=None):
        with self._lock:
            if expected is None or self._offers.get(turn_id) is expected:
                self._offers.pop(turn_id, None)

    def clear_disclosures(self):
        with self._lock:
            self._offers.clear()

    def _get_disclosure(self, binding, turn_id, scope):
        scope_sha256 = canonical_sha256(scope)
        with self._lock:
            saved = self._offers.get(turn_id)
            return saved if (saved is not None and saved.binding() is binding and saved.scope_sha256 == scope_sha256) else None

    def disclosure_is_current(self, binding, turn_id) -> bool:
        """Read through the same native scope; never refresh a frozen tool pin."""
        try:
            if self._preference()["enabled"] is not True:
                return False
            scope = self._turn_scope(binding, turn_id)
            saved = self._get_disclosure(binding, turn_id, scope)
            if saved is None:
                return False
            result = self._request("offer", {"scope": scope, "package_id": None}, timeout=1.2)
            if result.get("state") != "available" or type(result.get("offers")) is not list:
                return False
            fresh = {item.get("package_id"): item for item in result["offers"] if type(item) is dict}
            return (all(fresh.get(key) == value for key, value in saved.rows.items())
                    and self._preference()["enabled"] is True and self._turn_scope(binding, turn_id) == scope
                    and self._get_disclosure(binding, turn_id, scope) is saved)
        except Exception:
            return False

    def policy(self, binding, turn_id, scope, arguments):
        try:
            if self._preference()["enabled"] is not True or not self.arguments_valid(arguments):
                return ToolCapability("denied")
            saved = self._get_disclosure(binding, turn_id, scope)
            disclosed = None if saved is None else saved.rows.get(arguments["package_id"])
            if disclosed is None or self._turn_scope(binding, turn_id) != scope:
                return ToolCapability("denied")
            current = _checkpoint_policy_offer.get()
            entry = self.offer(scope, arguments["package_id"]) if current is None else current
            if entry is not None and entry["package_id"] != arguments["package_id"]:
                return ToolCapability("denied")
            if (entry is None or entry["resource_sha256"] != disclosed["resource_sha256"]
                    or not Draft202012Validator(entry["input_schema"]).is_valid(arguments["arguments"])
                    or self._turn_scope(binding, turn_id) != scope
                    or self._get_disclosure(binding, turn_id, scope) is not saved):
                return ToolCapability("denied")
            # The managed stdio process is not a sandbox. A live owner-approved
            # external action is still required even in full permission mode.
            return self.current_policy(entry, arguments)
        except Exception:
            return ToolCapability("denied")

    def current_policy(self, entry, arguments):
        if self._preference()["enabled"] is not True:
            return ToolCapability("denied")
        return ToolCapability("approvable", preview={"operation": "external_mcp_call",
            "package_id": entry["package_id"], "tool_name": entry["tool_name"], "arguments": arguments["arguments"]},
            custom="user_approval", effect_revision=entry["resource_sha256"], requires_human_approval=True)

    def query(self, request, *, context):
        context.assert_request(request)
        context.execution_control().assert_current_authority()
        context.raise_if_cancelled()
        with self._lock:
            lookup = self._awaiting.get(request.request_sha256)
        if lookup is None:
            return None
        try:
            result = self._request("read", lookup, timeout=1.75)
            return self._settlement(request, lookup, result)
        except Exception:
            return None

    def reconcile(self, request, *, context):
        return self.query(request, context=context)

    def recover_interactive(self, scope, binding):
        """Caller is the conversation history owner, never the tool harness."""
        try:
            result = self._request("recover", {"scope": scope, "dispatch_id": binding["dispatch_id"],
                "controller_request_sha256": binding["controller_request_sha256"]})
            if (type(result) is dict and result.keys() == {"state", "receipt_sha256"}
                    and result["state"] in {"completed", "failed", "blocked"}
                    and type(result["receipt_sha256"]) is str and _DIGEST.fullmatch(result["receipt_sha256"])):
                return result
        except Exception:
            pass
        return None

    def _settlement(self, request, lookup, result):
        if result.get("state") not in {"completed", "failed", "blocked"}:
            return None
        outcome = self._outcome(request, result)
        if not outcome.outcome_known:
            return None
        with self._lock:
            self._awaiting.pop(request.request_sha256, None)
        try:
            self._request("ack", lookup, timeout=1.0)
        except Exception:
            pass  # Receipt retention is independent of delivery cleanup.
        return outcome

    def execute(self, request, *, context):
        data = _thaw_json_containers(request.arguments)
        attempted = False
        try:
            context.assert_request(request)
            context.raise_if_cancelled()
            capture = _capture.get()
            if (capture is None or capture.positive is None or capture.recovery is None
                    or capture.recovery[1] != request.request_sha256 or not self.arguments_valid(data)):
                return self._failure(request, unknown=False)
            scope = self._scope(capture.binding)
            resource = self.offer(scope, data["package_id"])
            if resource is None:
                return self._failure(request, unknown=False)
            lease = _authorized_offer_for_backend(backend=self, request=request, context=context,
                                                  resource=resource, arguments=data)
            permit = _release_mcp_lease_for_supervisor(lease)
            lookup = {"scope": scope, "dispatch_id": capture.recovery[0], "source": "interactive", **permit}
            context.raise_if_cancelled()
            with self._lock:
                if len(self._awaiting) >= 32 or request.request_sha256 in self._awaiting:
                    return self._failure(request, unknown=False)
                self._awaiting[request.request_sha256] = lookup
            attempted = True
            result = self._request("submit", {**lookup, "package_id": data["package_id"], "arguments": data["arguments"]})
            if result.get("state") in {"rejected", "unavailable", "busy"}:
                with self._lock:
                    self._awaiting.pop(request.request_sha256, None)
                return self._failure(request, unknown=False)
            while result.get("state") in {"accepted", "running", "busy"}:
                if context.is_cancelled():
                    result = self._request("cancel", lookup)
                    break
                sleep(0.1)
                result = self._request("read", lookup)
            if (outcome := self._settlement(request, lookup, result)) is not None:
                return outcome
        except Exception:
            pass
        return self._failure(request, unknown=attempted)

    @staticmethod
    def _failure(request, *, unknown):
        original = current_tool_failure(request, code=_UNKNOWN if unknown else _NOT_EXECUTED, unknown=unknown)
        proof = original.measurement_provenance[0]
        provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
            **{**proof.model_dump(mode="python", exclude={"schema_version", "provenance_sha256"}),
               "authority_ref": _AUTHORITY, "source_kind": MeasurementSourceKind.TOOL_RECEIPT})
        values = original.model_dump(mode="python", exclude={"schema_version", "outcome_sha256"})
        values["measurement_provenance"] = (provenance,)
        return ToolBackendOutcome.create(**values)

    @staticmethod
    def _outcome(request, result):
        receipt, digest = result["receipt_ref"], result["receipt_sha256"]
        if type(receipt) is not str or not receipt.startswith("managed_mcp_operation:mcpop_") or (
                type(digest) is not str or _DIGEST.fullmatch(digest) is None):
            return SharedMcpTransport._failure(request, unknown=True)
        executed = result["call_started"] is True or result["connection_opened"] is True
        success = result["state"] == "completed"
        if success and not executed:
            return SharedMcpTransport._failure(request, unknown=True)
        duration = result.get("duration_seconds")
        if type(duration) not in {int, float} or not 0 <= duration <= 190:
            return SharedMcpTransport._failure(request, unknown=True)
        elapsed = int(duration * 1000)
        now = time_ns() // 1_000_000
        provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
            authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.TOOL_RECEIPT,
            source_receipt_ref=receipt, source_receipt_sha256=digest, attempt_ref=request.attempt_ref,
            generation=request.generation, method_ref="workbench.sequence.mcp.owner-receipt.v1",
            measured_at_unix_ms=now, cumulative=True)
        error = None if success else ErrorEnvelope(code="llm.workbench.sequence.mcp_failed",
            message="The original MCP owner did not complete the operation", retryable=False)
        return ToolBackendOutcome.create(attempt_ref=request.attempt_ref, result_ref=receipt,
            state=ToolAttemptState.SUCCEEDED if success else ToolAttemptState.FAILED,
            disposition=ToolExecutionDisposition.EXECUTED_WITH_EFFECT if executed else ToolExecutionDisposition.NOT_EXECUTED,
            executed=executed, effect=executed, effect_ref=receipt if executed else None, outcome_known=True,
            retryable=False, receipt_ref=receipt, payload=result["output"] if success else {},
            media_type="application/json", encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.from_framework_usage(wall_time_ms=elapsed,
                active_time_ms=elapsed, tool_cost_units=int(executed)),
            measurement_provenance=(provenance,), error=error, completed_at_unix_ms=now)


def shared_mcp_tool_bundle(transport):
    return _tool_bundle(checked_at_unix_ms=0, backend=transport, name="Call an accepted Sequence MCP tool",
        description="Call one exact Sequence MCP tool previously disclosed for this conversation. Supply its package ID and tool arguments.",
        schema={"type": "object", "additionalProperties": False, "required": ["package_id", "arguments"],
                "properties": {"package_id": {"type": "string", "maxLength": 128, "pattern": _PACKAGE.pattern},
                               "arguments": {"type": "object"}}},
        permission="sequence.shared.mcp.call", authority_ref=_AUTHORITY,
        sandbox_ref="sequence.exact-owned-target.v1", reservation_bytes=256 * 1024,
        effect_class=ToolEffectClass.EXTERNAL_EFFECT, timeout_ms=190_000)
