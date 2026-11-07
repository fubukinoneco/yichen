from __future__ import annotations

from datetime import datetime

from ..contracts import (
    ProtocolGuardDecision,
    ProtocolRuntimeGuardConfig,
    ProtocolRuntimeGuardState,
    utc_now,
)
from ..contracts.common import ensure_utc


class ProtocolRuntimeGuard:
    def __init__(
        self,
        *,
        config: ProtocolRuntimeGuardConfig | None = None,
    ) -> None:
        self.config = config or ProtocolRuntimeGuardConfig()

    def initial_state(self) -> ProtocolRuntimeGuardState:
        return ProtocolRuntimeGuardState()

    def check_before_step(
        self,
        state: ProtocolRuntimeGuardState,
        *,
        now: datetime | None = None,
        already_admitted: bool = False,
    ) -> ProtocolGuardDecision:
        checked_now = ensure_utc(now) if now is not None else utc_now()
        elapsed = (checked_now - state.started_at).total_seconds()
        if elapsed > self.config.timeout_seconds:
            return ProtocolGuardDecision(
                allowed=False,
                reason_code="timeout",
                message="The ability protocol runtime exceeded its time limit.",
                state=state,
            )
        if not already_admitted and state.step_count >= self.config.max_steps:
            return ProtocolGuardDecision(
                allowed=False,
                reason_code="step_limit",
                message="The ability protocol runtime exceeded its step limit.",
                state=state,
            )
        return ProtocolGuardDecision(
            allowed=True,
            reason_code="allowed",
            message="The next protocol step is allowed.",
            state=state,
        )

    def record_node_step(
        self,
        state: ProtocolRuntimeGuardState,
        *,
        node_id: str,
        now: datetime | None = None,
    ) -> ProtocolGuardDecision:
        decision = self.check_before_step(state, now=now)
        if not decision.allowed:
            return decision
        node_id = node_id.strip()
        visits = dict(state.node_visits)
        visits[node_id] = visits.get(node_id, 0) + 1
        updated = ProtocolRuntimeGuardState(
            started_at=state.started_at,
            step_count=state.step_count + 1,
            node_visits=visits,
        )
        if visits[node_id] > self.config.max_node_visits:
            return ProtocolGuardDecision(
                allowed=False,
                reason_code="node_loop",
                message="The ability protocol runtime repeated one node too many times.",
                state=updated,
            )
        return ProtocolGuardDecision(
            allowed=True,
            reason_code="allowed",
            message="The protocol node step was recorded.",
            state=updated,
        )
