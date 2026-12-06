"""Finite private wire names and settlement identities shared by the Sequence owners."""

from __future__ import annotations

import hashlib
import json
import re
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, JsonValue

from .effect_measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .generated_digests import create_with_digests
from .tool_package_host_wire import ToolPackageHostWireResult

MCP_GATE_OPERATION = "host.workbench.sequence.mcp_gate"
MCP_GATE_ROUTE = "beichen-workbench-sequence-mcp-authority"
MCP_GATE_REQUEST_PREFIX = "private-workbench-sequence-"
MCP_GATE_MAX_OUTPUT_BYTES = 1024
MCP_BORROW_ROUTE = "llm-workbench-sequence-mcp"
MCP_BORROW_OPERATION = "llm.workbench.sequence.mcp"
MCP_NATIVE_OPERATIONS = frozenset({"host.workbench.sequence.mcp_offer", "host.workbench.sequence.mcp_submit",
                                  "host.workbench.sequence.mcp_read", "host.workbench.sequence.mcp_cancel",
                                  "host.workbench.sequence.mcp_ack", "host.workbench.sequence.mcp_recover"})

MCP_HISTORY_FIELD = "_sequence_mcp_v1"


class _McpTaskFailure(BaseModel):
    model_config = ConfigDict(extra='forbid', frozen=True, strict=True)

    code: Literal['llm.workbench.sequence.mcp_failed'] = 'llm.workbench.sequence.mcp_failed'
    message: Literal['The original MCP owner did not complete the operation'] = 'The original MCP owner did not complete the operation'
    retryable: Literal[False] = False
    details: dict[str, JsonValue] = Field(default_factory=dict)
    cause_ref: None = None


def task_mcp_receipt(*, attempt_ref, generation, receipt_ref, receipt_sha256, measured_at_unix_ms,
                     elapsed_ms, succeeded, executed, output) -> dict:
    """Project the original owner result into the unchanged native Task wire."""
    provenance = create_with_digests(MeasurementProvenance, digest_fields=('provenance_sha256',),
        authority_ref='host:private-tools.native-json.v1', source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
        source_receipt_ref=receipt_ref, source_receipt_sha256=receipt_sha256, attempt_ref=attempt_ref,
        generation=generation, measured_at_unix_ms=measured_at_unix_ms,
        method_ref='workbench.sequence.mcp.owner-receipt.v1', cumulative=True)
    usage = MeasuredBudgetVector.from_framework_usage(wall_time_ms=elapsed_ms, active_time_ms=elapsed_ms,
                                                     tool_cost_units=int(executed))
    return ToolPackageHostWireResult[_McpTaskFailure, JsonValue](
        attempt_ref=attempt_ref, result_ref=receipt_ref, status='succeeded' if succeeded else 'failed',
        disposition='applied' if succeeded else 'execution_failed' if executed else 'not_executed',
        outcome_known=True, executed=executed, effect=executed, effect_ref=receipt_ref if executed else None,
        receipt_ref=receipt_ref, retryable=False, result=output if succeeded else {},
        cumulative_usage=usage, measurement_provenance=(provenance,), completed_at_unix_ms=measured_at_unix_ms,
        error=None if succeeded else _McpTaskFailure(),
    ).model_dump(mode='json')


def _interactive_history_binding_valid(value: object) -> bool:
    return (type(value) is dict and value.keys() == {"dispatch_id", "controller_request_sha256", "owner_sha256"}
            and all(type(value[key]) is str and re.fullmatch(r"[a-f0-9]{" + str(size) + r"}", value[key])
                    for key, size in (("dispatch_id", 32), ("controller_request_sha256", 64), ("owner_sha256", 64))))


def _interactive_history_owner(scope: dict) -> str:
    parts = ["sequence.mcp.history-owner.v1", scope["owner_person_id"], scope["subject_id"], scope["workspace_id"],
             scope["project_id"], scope["conversation_id"], scope["owner_epoch"]]
    return hashlib.sha256(json.dumps(parts, ensure_ascii=False, separators=(",", ":")).encode("utf-8")).hexdigest()


def _interactive_recovery_digest(scope: dict, dispatch_id: str, controller_sha256: str) -> str:
    # Old process and sign-in epochs are not reusable permissions. The
    # conversation's original owner and exact physical attempt still bind readback.
    parts = ["sequence.mcp.interactive-recovery.v1", _interactive_history_owner(scope), dispatch_id, controller_sha256]
    return hashlib.sha256(json.dumps(parts, ensure_ascii=False, separators=(",", ":")).encode("utf-8")).hexdigest()
