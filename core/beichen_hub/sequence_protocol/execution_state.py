from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from ..contracts import ProtocolRuntimeGuardState


@dataclass(slots=True)
class ProtocolExecutionBudget:
    """One original guard allowance shared by nested protocol invocations."""

    state: ProtocolRuntimeGuardState = field(default_factory=ProtocolRuntimeGuardState)
    active_pins: list[str] = field(default_factory=list)
    step_limits: list[tuple[int, int]] = field(default_factory=list)

    def checkpoint(self) -> dict[str, Any]:
        return {"state": self.state.model_dump(mode="json")}

    @classmethod
    def from_checkpoint(cls, value: dict[str, Any]) -> "ProtocolExecutionBudget":
        return cls(state=ProtocolRuntimeGuardState.model_validate(value["state"]))
