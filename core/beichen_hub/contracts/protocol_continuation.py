from __future__ import annotations

from typing import Literal

from pydantic import Field, PrivateAttr

from .common import ContractModel, ExecutionId, InvocationId, RunId
from .work_thread import LogicalWorkThreadRef


class ProtocolToolContinuation(ContractModel):
    """Host evidence of an admitted child, never a business-JSON directive."""

    owner_id: Literal["beichen.sequence_protocol", "beichen.skill.agent_runner"]
    protocol_invocation_id: InvocationId
    protocol_id: str = Field(pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$", max_length=256)
    protocol_version: str = Field(min_length=1, max_length=64)
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    run_id: RunId
    original_execution_id: ExecutionId
    logical_work_thread: LogicalWorkThreadRef | None = None
    _host_issued: bool = PrivateAttr(default=False)

    @property
    def host_issued(self) -> bool:
        return self._host_issued

    def mark_host_issued(self) -> "ProtocolToolContinuation":
        self._host_issued = True
        return self
