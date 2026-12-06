from __future__ import annotations

from ..contracts import canonical_json_hash, utc_now
from ..lifecycle_budget import BudgetRenewalContext, RunBudgetController
from ..responsibility.contracts import BudgetDimension
from .dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus, ProtocolNodeOwnerPort


class BudgetedNodeOwnerPort:
    def __init__(self, port: ProtocolNodeOwnerPort, controller: RunBudgetController) -> None:
        self.port, self.controller = port, controller

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        if request.pending_child_receipt is not None:
            return self.port.dispatch(request)
        context = request.owner_context
        if context is None or request.protocol_invocation_id is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "node_budget_owner_missing", "The node has no original Run budget owner.")
        segment = self.controller.ensure_segment(context.run_id, budget_owner_run_id=context.budget_owner_run_id)
        operation = canonical_json_hash({"invocation": request.protocol_invocation_id, "node": request.node.node_id,
                                         "attempt": request.node_attempt})
        reservation = self.controller.reserve_tool_batch(segment, operation_id=f"sequence-node:{operation}", tool_calls=1,
            renewal=BudgetRenewalContext(progress_state={
                "account_id": segment.account.account_id, "run_id": segment.run_id,
                "account_revision": segment.account.revision,
                "consumed": {key.value: value for key, value in segment.account.consumed.items()},
            }, progress_summary="Execute one admitted protocol owner node within the original Run allowance.", requested_at=utc_now()))
        if reservation.reservation is None:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED, "node_budget_exhausted",
                "The original Run allowance cannot admit this protocol node.")
        try:
            result = self.port.dispatch(request)
            if result.status == ProtocolNodeDispatchStatus.UNCERTAIN:
                self.controller.mark_uncertain(reservation.reservation)
            else:
                self.controller.settle(reservation.reservation, actual={
                    BudgetDimension.TOOL_CALLS: 1,
                })
        except Exception:
            self.controller.mark_uncertain(reservation.reservation)
            raise
        return result
