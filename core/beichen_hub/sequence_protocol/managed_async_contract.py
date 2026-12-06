from __future__ import annotations

from copy import deepcopy
from dataclasses import dataclass
from typing import Any

from ..contracts import ProtocolRuntimeResult


@dataclass(frozen=True, slots=True)
class ManagedAsyncNodeContract:
    owner_id: str
    input_schema: dict[str, Any]
    output_schema: dict[str, Any]


def async_input_schema(business_schema: dict[str, Any]) -> dict[str, Any]:
    return {"type": "object", "properties": {
        "input": deepcopy(business_schema),
        "resume_invocation_id": {"type": "string", "minLength": 1, "maxLength": 256},
    }, "additionalProperties": False, "oneOf": [
        {"required": ["input"], "not": {"required": ["resume_invocation_id"]}},
        {"required": ["resume_invocation_id"], "not": {"required": ["input"]}},
    ]}


def async_output_schema(business_schema: dict[str, Any]) -> dict[str, Any]:
    return {"type": "object", "properties": {
        "status": {"type": "string", "enum": ["completed", "awaiting_child", "blocked", "failed", "uncertain"]},
        "protocol_invocation_id": {"type": "string"},
        "protocol_id": {"type": "string"}, "protocol_version": {"type": "string"},
        "reason_code": {"type": "string"}, "message": {"type": "string"},
        "output": deepcopy(business_schema),
        "node_receipts": {"type": "array", "items": {"type": "object"}},
    }, "required": ["status", "protocol_invocation_id", "protocol_id", "protocol_version", "reason_code", "message", "node_receipts"],
    "additionalProperties": False,
    "if": {"properties": {"status": {"const": "completed"}}},
    "then": {"required": ["output"]}, "else": {"not": {"required": ["output"]}}}


def business_contract(input_schema: dict[str, Any], output_schema: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    try:
        inputs = input_schema["properties"]["input"]
        outputs = output_schema["properties"]["output"]
        if (not isinstance(inputs, dict) or not isinstance(outputs, dict)
                or inputs.get("type") != "object" or outputs.get("type") != "object"
                or input_schema != async_input_schema(inputs) or output_schema != async_output_schema(outputs)):
            raise ValueError("managed async tools require the explicit input/resume and status/output envelope")
    except (KeyError, TypeError) as exc:
        raise ValueError("managed async tools require the explicit input/resume and status/output envelope") from exc
    return deepcopy(inputs), deepcopy(outputs)


def runtime_envelope(result: ProtocolRuntimeResult) -> dict[str, Any]:
    partial = result.status.value == "cancelled_partial"
    # Historical promoted TOOL schemas have no partial enum. Keep their pins
    # stable and use the conservative, non-refundable uncertainty projection.
    output: dict[str, Any] = {
        "status": "uncertain" if partial else result.status.value, "protocol_invocation_id": str(result.invocation_id),
        "protocol_id": result.protocol_id, "protocol_version": str(result.protocol_version),
        "reason_code": "protocol_cancelled_partial" if partial else result.reason_code, "message": result.message,
        "node_receipts": result.node_receipts,
    }
    if result.status.value == "completed":
        output["output"] = result.output
    return output
