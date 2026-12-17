from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, replace
from enum import StrEnum
from typing import Any, Protocol

from ..contracts import (
    AbilityProtocol,
    CapabilityCatalogSnapshot,
    ProtocolNode,
    ProtocolNodeType,
    ToolCallItem,
    ToolExecutionStatus,
    sequence_canonical_hash,
)
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED, HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID, HubRuntimeError
from ..capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from ..capabilities.provider import ToolExecutionContext
from ..contracts.protocol_continuation import ProtocolToolContinuation
from .managed_async_contract import ManagedAsyncNodeContract


class ProtocolNodeDispatchStatus(StrEnum):
    COMPLETED = "completed"
    AWAITING_CHILD = "awaiting_child"
    BLOCKED = "blocked"
    FAILED = "failed"
    UNCERTAIN = "uncertain"
    CANCELLED_PARTIAL = "cancelled_partial"


@dataclass(frozen=True, slots=True)
class ProtocolNodeDispatchRequest:
    protocol: AbilityProtocol
    node: ProtocolNode
    context: Mapping[str, Any]
    protocol_invocation_id: str | None = None
    node_attempt: int = 1
    owner_context: Any = None
    cancellation_check: Callable[[], bool] | None = None
    execution_budget: Any = None
    pending_child_receipt: Mapping[str, Any] | None = None


@dataclass(frozen=True, slots=True)
class ProtocolNodeDispatchResult:
    status: ProtocolNodeDispatchStatus
    reason_code: str
    message: str
    output: Any = None
    child_receipt: Mapping[str, Any] | None = None

    def __post_init__(self) -> None:
        if not self.reason_code.strip() or not self.message.strip():
            raise ValueError("node dispatch results require a reason and message")
        if self.status in {ProtocolNodeDispatchStatus.COMPLETED, ProtocolNodeDispatchStatus.AWAITING_CHILD}:
            if self.child_receipt is None:
                raise ValueError("completed or awaiting node dispatches require a child receipt")


class ProtocolNodeOwnerPort(Protocol):
    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult: ...


class PublishedPolicyCompatibilityPort:
    """No-authority adapter for declarative POLICY nodes in frozen protocols."""

    def __init__(self, allowed_nodes: frozenset[tuple[str, str, str]]) -> None:
        self._allowed_nodes = allowed_nodes

    @classmethod
    def from_protocols(
        cls,
        protocols: tuple[AbilityProtocol, ...],
    ) -> "PublishedPolicyCompatibilityPort":
        return cls(
            frozenset(
                (protocol.protocol_id, protocol.version, node.node_id)
                for protocol in protocols
                for node in protocol.nodes
                if node.node_type == ProtocolNodeType.POLICY
            )
        )

    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult:
        key = (
            request.protocol.protocol_id,
            request.protocol.version,
            request.node.node_id,
        )
        if key not in self._allowed_nodes:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="policy_owner_port_unavailable",
                message="The POLICY node has no installed policy owner port.",
            )
        return ProtocolNodeDispatchResult(
            status=ProtocolNodeDispatchStatus.COMPLETED,
            reason_code="published_policy_compatibility_checked",
            message="The frozen protocol policy marker passed compatibility checks.",
            output={},
            child_receipt={
                "receipt_type": "published_policy_compatibility",
                "protocol_id": request.protocol.protocol_id,
                "protocol_version": request.protocol.version,
                "node_id": request.node.node_id,
                "grants_authority": False,
            },
        )


DISPATCHED_NODE_TYPES = frozenset(
    {
        ProtocolNodeType.TOOL,
        ProtocolNodeType.SCRIPT,
        ProtocolNodeType.MCP,
        ProtocolNodeType.SKILL,
        ProtocolNodeType.PROTOCOL,
        ProtocolNodeType.LLM_STEP,
        ProtocolNodeType.FRONTEND,
        ProtocolNodeType.MEMORY,
        ProtocolNodeType.POLICY,
    }
)


class ProtocolNodeDispatcher:
    """Narrow owner-port seam in front of the existing sequence runtime.

    The dispatcher does not discover services and it never falls back to an
    implementation selected by protocol input. A node type is executable only
    when its owner explicitly installs a port.
    """

    def __init__(
        self,
        owner_ports: Mapping[ProtocolNodeType, ProtocolNodeOwnerPort] | None = None,
    ) -> None:
        ports = dict(owner_ports or {})
        unsupported = set(ports) - DISPATCHED_NODE_TYPES
        if unsupported:
            names = ", ".join(sorted(item.value for item in unsupported))
            raise ValueError(f"dispatcher ports are not valid for node types: {names}")
        self._owner_ports = ports

    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult:
        node_type = request.node.node_type
        if node_type not in DISPATCHED_NODE_TYPES:
            raise ValueError(f"node type {node_type.value} is not dispatcher-owned")
        port = self._owner_ports.get(node_type)
        if port is None:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code=f"{node_type.value}_owner_port_unavailable",
                message=(
                    f"The {node_type.value} protocol node has no installed owner port."
                ),
            )
        if request.cancellation_check is not None and request.cancellation_check():
            return ProtocolNodeDispatchResult(
                status=(ProtocolNodeDispatchStatus.UNCERTAIN if request.pending_child_receipt is not None
                        else ProtocolNodeDispatchStatus.BLOCKED),
                reason_code="protocol_node_cancelled",
                message="The protocol node was cancelled before owner dispatch.",
                child_receipt=request.pending_child_receipt,
            )
        try:
            result = port.dispatch(request)
        except Exception as exc:
            depth_limit = (isinstance(exc, HubRuntimeError)
                           and exc.code == HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID
                           and exc.details.get("reason_code") == "protocol_depth_limit")
            return ProtocolNodeDispatchResult(
                status=(ProtocolNodeDispatchStatus.UNCERTAIN
                        if request.pending_child_receipt is not None
                        or isinstance(exc, HubRuntimeError) and exc.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
                        else ProtocolNodeDispatchStatus.FAILED),
                reason_code="protocol_depth_limit" if depth_limit else f"{node_type.value}_owner_port_failed",
                message=exc.message if depth_limit else f"The {node_type.value} protocol owner port failed.",
                child_receipt=request.pending_child_receipt,
            )
        if not isinstance(result, ProtocolNodeDispatchResult):
            return ProtocolNodeDispatchResult(
                status=(ProtocolNodeDispatchStatus.UNCERTAIN if request.pending_child_receipt is not None
                        else ProtocolNodeDispatchStatus.FAILED),
                reason_code=f"{node_type.value}_owner_port_invalid",
                message=(
                    f"The {node_type.value} protocol owner port returned an "
                    "invalid result."
                ),
                child_receipt=request.pending_child_receipt,
            )
        if (request.pending_child_receipt is not None
                and result.status in {ProtocolNodeDispatchStatus.BLOCKED, ProtocolNodeDispatchStatus.FAILED}
                and result.child_receipt is None):
            return replace(result, status=ProtocolNodeDispatchStatus.UNCERTAIN,
                           child_receipt=request.pending_child_receipt)
        return result

    def with_owner_port(
        self,
        node_type: ProtocolNodeType,
        port: ProtocolNodeOwnerPort,
    ) -> "ProtocolNodeDispatcher":
        ports = dict(self._owner_ports)
        ports[node_type] = port
        return ProtocolNodeDispatcher(ports)


class CapabilityExecutionService(Protocol):
    def execute_ordered(
        self,
        calls: list[ToolCallItem],
        *,
        catalog: Any,
        context: Any,
        prepared_requests: Any = None,
        prepared_from_index: Any = None,
    ) -> Any: ...


@dataclass(frozen=True, slots=True)
class CapabilityExecutorNodePort:
    """TOOL owner-port adapter for the existing CapabilityExecutor.

    Trusted composition supplies the execution context and argument resolver.
    Protocol input cannot manufacture either identity or a catalog snapshot.
    """

    executor: CapabilityExecutionService
    context_factory: Callable[[ProtocolNodeDispatchRequest], Any]
    argument_resolver: Callable[
        [ProtocolNodeDispatchRequest], Mapping[str, Any]
    ] = field(default=lambda _request: {})
    async_contract_resolver: Callable[
        [Any, ToolExecutionContext], ManagedAsyncNodeContract | None
    ] | None = None
    continuation_validator: Callable[
        [ProtocolToolContinuation, ToolExecutionContext], ProtocolToolContinuation
    ] | None = None

    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult:
        ref = request.node.interface_ref
        if ref is None:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_interface_reference_missing",
                message="The TOOL node has no registered capability reference.",
            )
        execution_context = self.context_factory(request)
        if execution_context is None:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_owner_context_unavailable",
                message="The TOOL node has no trusted owner execution context.",
            )
        if not isinstance(execution_context, ToolExecutionContext):
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_owner_context_invalid",
                message="The TOOL node owner context is not a trusted execution context.",
            )
        parent_operation_id = execution_context.current_execution_id
        if parent_operation_id is None or request.protocol_invocation_id is None:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_parent_operation_binding_missing",
                message="The TOOL node has no trusted parent protocol operation binding.",
            )
        thread = execution_context.logical_work_thread
        child_binding = ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.ABILITY_PROTOCOL,
            run_id=execution_context.run_id,
            invocation_id=execution_context.invocation_id,
            source_adapter=execution_context.source.adapter,
            source_instance_id=execution_context.source.instance_id,
            logical_thread_id=(thread.thread_id if thread is not None else None),
            logical_thread_generation=(
                thread.generation if thread is not None else None
            ),
            thread_bound=thread is not None,
            parent_operation_id=str(parent_operation_id),
            protocol_invocation_id=request.protocol_invocation_id,
            protocol_node_id=request.node.node_id,
        )
        execution_context = replace(
            execution_context,
            current_execution_id=None,
            caller_binding=child_binding,
            invocation_grants=None,
            provider_invocation_admitted_at=None,
            model_generation=None,
            model_configuration_revision=None,
            allow_legacy_model_without_invocation_grant=False,
            protocol_execution_budget=request.execution_budget,
        )
        catalog = execution_context.catalog_snapshot
        definition = next(
            (
                item
                for item in catalog.capabilities
                if item.capability_id == ref.ref_id or item.llm_name == ref.ref_id
            ),
            None,
        )
        if definition is None:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_capability_not_disclosed",
                message="The TOOL node does not reference the supplied catalog.",
            )
        owner_binding = request.node.metadata.get("owner_binding")
        if owner_binding is not None and (
            not isinstance(owner_binding, dict)
            or owner_binding.get("kind") != "tool"
            or owner_binding.get("ref_id") != definition.capability_id
            or owner_binding.get("definition_hash") != definition.definition_hash
        ):
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.BLOCKED,
                reason_code="tool_definition_pin_mismatch",
                message="The TOOL node no longer matches its accepted owner definition pin.",
            )
        child_catalog = CapabilityCatalogSnapshot.create(
            generation=catalog.generation,
            work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode,
            capabilities=catalog.capabilities,
            packages=catalog.packages,
            provider_capability_ids=sorted(set(catalog.provider_capability_ids) | {definition.capability_id}),
        )
        execution_context = replace(execution_context, catalog_snapshot=child_catalog)
        async_contract = self.async_contract_resolver(definition, execution_context) if self.async_contract_resolver else None
        continuation = None
        if request.pending_child_receipt is not None:
            saved = request.pending_child_receipt
            if (saved.get("receipt_type") != "capability_protocol_continuation"
                    or saved.get("target_definition_hash") != definition.definition_hash
                    or async_contract is None or self.continuation_validator is None):
                return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                    reason_code="tool_continuation_binding_changed", message="The admitted TOOL child no longer has its exact installed async owner.",
                    child_receipt=saved)
            try:
                continuation = ProtocolToolContinuation.model_validate(saved["continuation"])
                continuation = self.continuation_validator(continuation, execution_context)
                if not continuation.host_issued or continuation.owner_id != async_contract.owner_id:
                    raise ValueError("the saved TOOL continuation has another execution owner")
            except Exception:
                return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                    reason_code="tool_continuation_invalid", message="The original TOOL admission could not be verified; it was not reissued.",
                    child_receipt=saved)
            arguments = {"resume_invocation_id": continuation.protocol_invocation_id}
        else:
            arguments = dict(self.argument_resolver(request))
            if async_contract is not None:
                arguments = {"input": arguments}
        child_call_id = sequence_canonical_hash({
            "invocation_id": request.protocol_invocation_id,
            "node_id": request.node.node_id,
            "attempt": request.node_attempt,
            "definition_hash": definition.definition_hash,
            **({"resume_parent_operation_id": str(parent_operation_id),
                "continuation_invocation_id": continuation.protocol_invocation_id} if continuation is not None else {}),
        })
        batch = self.executor.execute_ordered(
            [ToolCallItem(tool_call_id=f"call_{child_call_id[:32]}", tool_name=definition.llm_name, arguments=arguments)],
            catalog=child_catalog,
            context=execution_context,
        )
        if not batch.results:
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.FAILED,
                reason_code="tool_execution_result_missing",
                message="The capability executor returned no child result.",
            )
        child = batch.results[0]
        child_receipt = {
            "receipt_type": "capability_execution",
            "execution_id": child.execution_id,
            "capability_id": child.capability_id,
            "status": child.status.value,
            "catalog_generation": child.catalog_generation,
            "catalog_hash": child.catalog_hash,
            "parent_operation_id": str(parent_operation_id),
            "protocol_invocation_id": request.protocol_invocation_id,
            "protocol_node_id": request.node.node_id,
            "node_attempt": request.node_attempt,
            "target_definition_hash": getattr(definition, "definition_hash", None),
        }
        if child.status == ToolExecutionStatus.SUCCEEDED:
            if child.protocol_continuation is not None:
                if (async_contract is None or self.continuation_validator is None
                        or child.protocol_continuation.owner_id != async_contract.owner_id):
                    return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                        reason_code="tool_async_owner_unresolved", message="An actual TOOL admission has no installed node contract; no downstream business value was produced.",
                        child_receipt=child_receipt)
                checked = self.continuation_validator(child.protocol_continuation, execution_context)
                return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.AWAITING_CHILD,
                    reason_code="tool_child_admitted", message="The TOOL owner admitted its actual child; downstream nodes await the business result.",
                    child_receipt={**child_receipt, "receipt_type": "capability_protocol_continuation",
                                   "continuation": checked.model_dump(mode="json")})
            output = child.output
            if async_contract is not None:
                if not isinstance(output, dict) or output.get("status") != "completed" or "output" not in output:
                    terminal_status = {
                        "blocked": ProtocolNodeDispatchStatus.BLOCKED,
                        "failed": ProtocolNodeDispatchStatus.FAILED,
                        "uncertain": ProtocolNodeDispatchStatus.UNCERTAIN,
                        "cancelled_partial": ProtocolNodeDispatchStatus.CANCELLED_PARTIAL,
                    }.get(output.get("status")) if isinstance(output, dict) else None
                    if (terminal_status == ProtocolNodeDispatchStatus.UNCERTAIN
                            and output.get("reason_code") == "protocol_cancelled_partial"):
                        terminal_status = ProtocolNodeDispatchStatus.CANCELLED_PARTIAL
                    if terminal_status is not None:
                        return ProtocolNodeDispatchResult(status=terminal_status,
                            reason_code=output.get("reason_code") or "tool_async_business_failed",
                            message=output.get("message") or "The installed async TOOL returned its actual non-completed result.",
                            output=output.get("output"),
                            child_receipt={**child_receipt, "owner_status": output["status"],
                                           "owner_reason_code": output.get("reason_code"),
                                           "owner_protocol_invocation_id": output.get("protocol_invocation_id"),
                                           "owner_node_receipts": output.get("node_receipts", [])})
                    return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                        reason_code="tool_async_business_result_missing", message="The installed async TOOL did not complete its business contract.",
                        child_receipt=child_receipt)
                output = output["output"]
                from jsonschema import Draft202012Validator
                Draft202012Validator(async_contract.output_schema).validate(output)
            if (request.protocol.protocol_id == "general_search.search"
                    and request.node.node_id == "fixed_search_script"
                    and child.capability_id == "xsy.network.search" and isinstance(output, dict)):
                # The published legacy sorter uses this field to distinguish owner
                # evidence (including an empty page) from caller-supplied results.
                output = {**output, "_full_results": output.get("top_5", [])}
            if child.response_attachments and isinstance(output, dict):
                output = {**output, "_response_attachments": [value.model_dump(mode="json") for value in child.response_attachments]}
            return ProtocolNodeDispatchResult(
                status=ProtocolNodeDispatchStatus.COMPLETED,
                reason_code="tool_execution_completed",
                message="The capability executor completed the TOOL node.",
                output=output,
                child_receipt=child_receipt,
            )
        if (child.status == ToolExecutionStatus.CANCELLED
                and child.error_code == HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED):
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED,
                "protocol_node_cancelled", "The executor deferred the node before its handler started.",
                child_receipt=child_receipt)
        blocked_statuses = {
            ToolExecutionStatus.CONFIRMATION_REQUIRED,
        }
        uncertain_statuses = {
            ToolExecutionStatus.TIMED_OUT,
            ToolExecutionStatus.UNCERTAIN,
            # The executor's cancelled receipt can mean it stopped waiting on
            # an already running handler. It does not prove rollback/no effect.
            ToolExecutionStatus.CANCELLED,
        }
        return ProtocolNodeDispatchResult(
            status=(
                ProtocolNodeDispatchStatus.UNCERTAIN
                if child.status in uncertain_statuses
                else (
                    ProtocolNodeDispatchStatus.BLOCKED
                    if child.status in blocked_statuses
                    else ProtocolNodeDispatchStatus.FAILED
                )
            ),
            reason_code=child.error_code or f"tool_execution_{child.status.value}",
            message=child.error_message or "The TOOL child execution did not succeed.",
            child_receipt=child_receipt,
        )
