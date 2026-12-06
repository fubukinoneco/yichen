"""Safe, read-only correlation for recorded chart and media calls."""
from __future__ import annotations

from collections.abc import Callable
import re
from typing import Any

from .contracts import ToolExecutionRequest, ToolExecutionStatus, TraceCategory, TraceRecord
from .errors import (
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_CONFIRMATION_REQUIRED,
    HUB_CAPABILITY_EXECUTION_CANCELLED,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_HANDLER_FAILED,
    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HUB_CAPABILITY_POLICY_DENIED,
    HUB_CAPABILITY_RESULT_TOO_LARGE,
    HUB_CAPABILITY_UNKNOWN,
    HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID,
)


_CHART = "beichen.data_chart.design"
_MEDIA = "beichen.media.reading"
_PROTOCOLS = {_CHART, _MEDIA}
_STAGES = {"navigate", "select", "submit", "exit"}
_BUSINESS_TOOLS = {
    "beichen.data_chart.design_stage": "data_chart_design_stage",
    "beichen.data_chart.render": "data_chart_render",
    "beichen.multimedia.read_media": "multimedia_read_media",
    "beichen.multimedia.read_segments": "multimedia_read_segments",
    "beichen.multimedia.extract_frames": "multimedia_extract_frames",
}
_ALIASES = {**{key: key for key in _BUSINESS_TOOLS}, **{name: key for key, name in _BUSINESS_TOOLS.items()}}
_TOOLS = {
    **_BUSINESS_TOOLS,
    "beichen.describe_capability": "beichen_describe_capability",
    "beichen.sequence.describe_protocol": "beichen_sequence_describe_protocol",
    "beichen.sequence.run_protocol": "beichen_sequence_run_protocol",
}
_ERRORS = {
    HUB_CAPABILITY_ARGUMENTS_INVALID, HUB_CAPABILITY_CATALOG_MISMATCH, HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_CONFIRMATION_REQUIRED, HUB_CAPABILITY_EXECUTION_CANCELLED, HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN, HUB_CAPABILITY_HANDLER_FAILED, HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HUB_CAPABILITY_POLICY_DENIED, HUB_CAPABILITY_RESULT_TOO_LARGE, HUB_CAPABILITY_UNKNOWN,
    HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID, "data_chart.cancelled", "data_chart.execution_busy",
    "data_chart.execution_failed", "data_chart.input_limit", "data_chart.invalid_request",
    "data_chart.invalid_result", "data_chart.missing_image", "data_chart.runtime_unavailable",
    "data_chart.source_conflict", "data_chart.source_receipt_invalid", "data_chart.source_scope_invalid",
}
_STATUSES = frozenset(status.value for status in ToolExecutionStatus)
_EXECUTION_ID = re.compile(r"exec_[0-9a-f]{32}")


def _known(value: object, choices: set[str] | frozenset[str]) -> str | None:
    return value if isinstance(value, str) and value in choices else None


def _field(mapping: object, key: str) -> Any:
    return mapping.get(key) if isinstance(mapping, dict) else None


def _requested_operation(tool: str, arguments: dict[str, Any]) -> tuple[str | None, str | None]:
    if tool == "beichen.describe_capability":
        kind, name = arguments.get("target_kind", "tool"), arguments.get("name")
        target = (_known(name, _PROTOCOLS) if kind == "ability_protocol" else
                  _ALIASES.get(name) if kind == "tool" and isinstance(name, str) else None)
        return target, "describe"
    if tool == "beichen.sequence.describe_protocol":
        return _known(arguments.get("protocol_id"), _PROTOCOLS), "describe"
    if tool == "beichen.sequence.run_protocol":
        target = _known(arguments.get("protocol_id"), _PROTOCOLS)
        if target is None:
            return None, None
        if "resume_invocation_id" in arguments:
            return target, "resume"
        if target == _CHART:
            return target, _known(_field(_field(arguments.get("input"), "request"), "action"), _STAGES)
        return target, "task"
    if tool == "beichen.data_chart.design_stage":
        return tool, _known(_field(arguments.get("request"), "action"), _STAGES)
    if tool == "beichen.multimedia.read_media" and "material_ref" in arguments:
        return tool, "continue_media"
    if tool == "beichen.multimedia.read_segments" and "cursor" in arguments:
        return tool, "read_segments_page"
    return tool, tool.rsplit(".", 1)[1]


def read_tool_flow(
    trace_record_id: str, *, read_trace: Callable[[str], TraceRecord | None],
    read_request: Callable[..., tuple[ToolExecutionRequest, str | None] | None],
) -> dict[str, Any]:
    unknown = {"schema_version": 1, "lookup_status": "unknown"}
    try:
        record = read_trace(trace_record_id)
    except Exception:
        return unknown
    if (record is None or record.trace_record_id != trace_record_id
            or record.source_component != "beichen.capability_executor"
            or record.run_id is None or record.invocation_id is None or record.tool_call_id is None):
        return unknown

    payload = record.payload
    execution = _field(payload, "execution_id")
    if not isinstance(execution, str) or not _EXECUTION_ID.fullmatch(execution):
        return unknown
    result_status = error_code = None
    if record.category == TraceCategory.TOOL_CALL and record.name in {"tool.execution.requested", "tool.execution.replayed"}:
        phase = "replayed" if record.name == "tool.execution.replayed" else "requested"
    elif record.category == TraceCategory.TOOL_RESULT:
        result_status = _known(_field(payload, "status"), _STATUSES)
        if result_status is None or record.name != f"tool.execution.{result_status}":
            return unknown
        phase = "result"
        raw_error = _field(payload, "error_code")
        if raw_error is not None:
            error_code = _known(raw_error, _ERRORS) or "other"
    else:
        return unknown

    tool, name = _field(payload, "capability_id"), _field(payload, "llm_name")
    tool = tool if isinstance(tool, str) and tool in _TOOLS and _TOOLS[tool] == name else None
    target = action = parent = None
    request_status = "unknown"
    if tool is not None:
        try:
            original = read_request(run_id=record.run_id, tool_call_id=record.tool_call_id, execution_id=execution)
        except Exception:
            original = None
        if original is not None:
            request, stored_parent = original
            if (request.run_id, request.invocation_id, request.tool_call_id, request.execution_id,
                    request.capability_id, request.llm_name, request.catalog_generation) == (
                    record.run_id, record.invocation_id, record.tool_call_id, execution, tool, name, record.generation):
                request_status = "verified"
                target, action = _requested_operation(tool, request.arguments)
                if isinstance(stored_parent, str) and stored_parent != execution and _EXECUTION_ID.fullmatch(stored_parent):
                    parent = stored_parent
    return {
        "schema_version": 1, "lookup_status": "found", "phase": phase,
        "trace_record_id": trace_record_id, "run_id": record.run_id, "invocation_id": record.invocation_id,
        "tool_call_id": record.tool_call_id, "execution_id": execution, "tool_ref": tool,
        "request_evidence": request_status, "requested_target": target, "requested_action": action,
        "parent_execution_id": parent, "result_status": result_status, "error_code": error_code,
    }
