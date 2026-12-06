"""MCP node execution through the same durable authored binding and real owner."""
from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from ..capabilities.provider import ToolExecutionContext
from ..capabilities.tool_package_contracts import OwnerBindingResolution
from ..capabilities.tool_package_provider import OwnedToolBindingHandler
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus
from .invocation_journal import ProtocolInvocationJournal
from .managed_mcp_owner import ManagedMcpExecution, ManagedMcpHandler, ManagedMcpOwner, mcp_operation_id


@dataclass(frozen=True, slots=True)
class ManagedMcpNodePort:
    owner: ManagedMcpOwner
    binding_resolver: Callable[[ProtocolNodeDispatchRequest], OwnerBindingResolution]
    authorizer: Callable[[ToolExecutionContext, str], str | None]
    invocation_journal: ProtocolInvocationJournal
    argument_resolver: Callable[[ProtocolNodeDispatchRequest], Mapping[str, Any]]

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        context = request.owner_context
        if (not isinstance(context, ToolExecutionContext) or context.current_execution_id is None
                or request.protocol_invocation_id is None or request.node_attempt < 1):
            return _blocked("mcp_parent_operation_binding_missing")
        if request.pending_child_receipt is not None:
            return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                reason_code="mcp_pending_effect_unconfirmed", message="A previously started MCP call cannot be replayed.",
                child_receipt=request.pending_child_receipt)
        try:
            arguments = dict(self.argument_resolver(request))
            resolution = self.binding_resolver(request)
            proxy = resolution.handler
            from .material_execution import MaterialExecutionBindingHandler, PendingMcpMaterialBindingHandler
            if isinstance(proxy, PendingMcpMaterialBindingHandler):
                admission_operation = mcp_operation_id(str(context.current_execution_id), request.protocol_invocation_id,
                    request.node.node_id, str(request.node_attempt), "material_admission", proxy.ref.binding_hash)

                def admitted(marker: dict[str, Any]) -> None:
                    self.invocation_journal.record_node(request.protocol_invocation_id, node_id=request.node.node_id,
                        status="child_started", receipt={**marker, "material_execution_ref": proxy.ref.model_dump(mode="json"),
                            "protocol_invocation_id": request.protocol_invocation_id, "protocol_node_id": request.node.node_id,
                            "node_attempt": request.node_attempt})

                resolution = proxy.admit(arguments, context, operation_id=admission_operation,
                                         admission=admitted, extra_authorizer=self.authorizer)
                proxy = resolution.handler
            if not resolution.execution_admissible or not isinstance(proxy, (OwnedToolBindingHandler, MaterialExecutionBindingHandler)):
                return _blocked("mcp_accepted_binding_unavailable")
            handler = proxy.unwrap_owner_handler(self.owner, context)
            if (not isinstance(handler, ManagedMcpHandler) or handler.owner is not self.owner
                    or resolution.effect_profile != handler.target.effect_profile
                    or request.node.interface_ref is None
                    or request.node.interface_ref.ref_id != handler.target.ref_id):
                return _blocked("mcp_accepted_binding_unavailable")
        except HubRuntimeError as exc:
            if exc.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN:
                receipt = dict(exc.details.get("mcp_receipt") or {"reason_code": exc.details.get("reason_code"),
                                                               "status": "effect_unknown"})
                try:
                    self.invocation_journal.record_node(request.protocol_invocation_id,
                        node_id=request.node.node_id, status="child_uncertain", receipt=receipt)
                except Exception:
                    receipt = {**receipt, "node_journal_unconfirmed": True}
                return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.UNCERTAIN,
                    reason_code=str(exc.details.get("reason_code") or "mcp_material_admission_uncertain"),
                    message="The original MCP discovery started without confirming its exact binding.", child_receipt=receipt)
            return _blocked("mcp_accepted_binding_unavailable")
        except Exception:
            return _blocked("mcp_accepted_binding_unavailable")
        invocation_id = request.protocol_invocation_id
        operation_id = mcp_operation_id(str(context.current_execution_id), invocation_id,
            request.node.node_id, str(request.node_attempt), handler.target.binding_hash)
        result = self.owner.execute(handler.target, arguments, context, operation_id=operation_id,
            cancellation_check=request.cancellation_check, extra_authorizer=self.authorizer,
            owned_registration=handler.owned_registration,
            launch_guard=lambda: proxy.assert_current_binding(context),
            lineage={"protocol_invocation_id": invocation_id, "protocol_id": request.protocol.protocol_id,
                "protocol_version": request.protocol.version, "protocol_node_id": request.node.node_id,
                "node_attempt": request.node_attempt},
            admission=lambda receipt: self.invocation_journal.record_node(invocation_id,
                node_id=request.node.node_id, status="child_started", receipt=receipt))
        if result.reason_code != "mcp_admission_not_recorded":
            try:
                self.invocation_journal.record_node(invocation_id, node_id=request.node.node_id,
                    status=f"child_{result.status.value}", receipt=result.receipt)
            except Exception:
                result = ManagedMcpExecution(ProtocolNodeDispatchStatus.UNCERTAIN, "mcp_child_result_not_recorded",
                    {**result.receipt, "status": "effect_unknown", "effect_status": "unknown"})
        return ProtocolNodeDispatchResult(status=result.status, reason_code=result.reason_code,
            message="The original MCP owner returned its observed call and transport outcome.",
            output=result.output, child_receipt=result.receipt)


def _blocked(reason_code: str) -> ProtocolNodeDispatchResult:
    return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.BLOCKED, reason_code=reason_code,
        message="The MCP node cannot start without its exact durable original-owner binding.")
